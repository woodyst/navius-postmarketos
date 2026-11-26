//! Ficheros de simulación en el dispositivo (historia 3.2a): aterrizaje,
//! lista y descarte.
//!
//! La lista **es el directorio** (D5): no hay índice propio que se pueda
//! desincronizar. Cada Fichero aterriza con `.parcial` + rename sólo después de
//! verificar el sha256 (D2); junto al `.parcial` se guarda una ficha lateral
//! con nombre, tamaño y sha —de ahí sale la reanudación— y junto al `.gpx`
//! definitivo, la versión y la hora de inicio para que abrir la lista no tenga
//! que escanear el GPX entero.
//!
//! Aquí sólo se mueven bytes y se escribe disco; las decisiones (nombre, tope,
//! orden de los offsets, sha256, reanudación) son de
//! `rd_core::enlace::canal::fichero` (AD-14). Un solo hilo, cero tokio.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use rd_core::contrato::{compatibilidad, Compatibilidad};
use rd_core::enlace::canal::fichero::{
    self, Ficha, Recepcion, RechazoFichero, EXT,
};

/// Subdirectorio de datos donde aterrizan los Ficheros. El mismo sitio que
/// fija `main.rs` para el resto de datos (`~/.local/share/navius`).
pub const SUBDIR: &str = "ficheros_sim";

/// Cabecera de la ficha lateral de un `.gpx` ya listado.
const FICHA_LATERAL: &str = "NAVIUS-FICHA 1";

pub fn directorio() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home).join(".local/share/navius").join(SUBDIR)
}

/// Una fila de la lista. `fecha_ms` es la hora de inicio del Fichero o, si no
/// se conoce, la del último cambio en disco: el diseño permite las dos.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnLista {
    pub nombre: String,
    pub version: String,
    pub fecha_ms: i64,
    pub tam: u64,
    /// Sólo cuando la ficha lateral lo trae; no se recalcula al listar.
    pub sha256: String,
}

/// Lo que devuelve `empezar`: o hay que transferir (con el offset desde el que
/// seguir) o el Fichero ya estaba idéntico y no se copia otra vez.
#[derive(Debug)]
pub enum Inicio {
    Transferir(Transferencia, u64),
    YaEstaba { nombre: String, version: String },
    /// El `.parcial` ya estaba completo y verificado: se renombró aquí mismo.
    Completado {
        nombre: String,
        version: String,
        aviso_version: Option<String>,
    },
}

/// Aviso de versión para la lista y los acuses. La versión de verdad la decide
/// el lector al cerrar (D3); esto sólo la pone en palabras para la pantalla.
pub fn aviso_de_version(version: &str) -> Option<String> {
    match compatibilidad(version) {
        Compatibilidad::Igual => None,
        _ => Some(format!(
            "el fichero declara la versión {version} y este Navius lee la {}: se lista con aviso",
            rd_core::contrato::VERSION_SOPORTADA
        )),
    }
}

/// Lo que devuelve `aceptar`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Evento {
    /// Trozo aceptado, contenido aún incompleto.
    Sigue { desde: u64, escrito: usize },
    /// Contenido completo, verificado y renombrado: ya está en la lista.
    Listo {
        nombre: String,
        version: String,
        aviso_version: Option<String>,
    },
}

/// Una transferencia en curso. El `File` del `.parcial` se abre al empezar y se
/// cierra al terminar; si la conexión se cae, el `.parcial` queda como estaba
/// para la reanudación.
#[derive(Debug)]
pub struct Transferencia {
    destino: PathBuf,
    parcial: PathBuf,
    meta: PathBuf,
    ficha: Ficha,
    recepcion: Recepcion,
    salida: Option<File>,
}

impl Transferencia {
    pub fn nombre(&self) -> &str {
        self.destino
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
    }

    pub fn ficha(&self) -> &Ficha {
        &self.ficha
    }

    #[cfg(test)]
    pub fn desde(&self) -> u64 {
        self.recepcion.offset()
    }

    /// Arranca (o reanuda) la recepción de `push` en `dir`. Los nombres
    /// ocupados se miran en el directorio: la lista es el directorio (D5), no
    /// una tabla aparte.
    pub fn empezar(dir: &Path, push: &Ficha) -> Result<Inicio, RechazoFichero> {
        push.validar()?;
        fs::create_dir_all(dir).map_err(|e| {
            RechazoFichero::nuevo(
                "disco",
                format!("no se pudo crear «{}»: {e}", dir.display()),
                "comprueba el espacio y los permisos de ~/.local/share/navius",
            )
        })?;

        // Ningún nombre se pisa (D3): si el mismo contenido ya está, es
        // idempotente; si es otro, se busca `nombre (n).gpx`.
        let mut ocupados: Vec<String> = fs::read_dir(dir)
            .map_err(|e| RechazoFichero::nuevo("disco", format!("no se pudo leer el directorio: {e}"), "reintenta"))?
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .filter(|n| n.to_ascii_lowercase().ends_with(EXT))
            .collect();
        ocupados.sort();
        // Primero el nombre original: si ya está con el mismo contenido, el
        // segundo envío es idempotente aunque haya un `(2)` de otro fichero.
        // Sólo si el original es otro contenido se busca un nombre libre.
        let mut nombre = push.nombre.clone();
        loop {
            let ruta = dir.join(&nombre);
            if !ruta.is_file() {
                break;
            }
            if let Some(v) = mismo_fichero(&ruta, push) {
                return Ok(Inicio::YaEstaba { nombre, version: v });
            }
            ocupados.push(nombre);
            nombre = fichero::nombre_libre(&push.nombre, &ocupados);
        }

        let destino = dir.join(&nombre);
        let parcial = dir.join(format!("{nombre}.parcial"));
        let meta = dir.join(format!("{nombre}.parcial.meta"));

        // Reanudar exige misma ficha (nombre original, tamaño y sha256) y que
        // los datos no pasen del tamaño. Cualquier otra cosa se empieza de
        // cero: un `.parcial` ajeno es basura, no una reanudación.
        let guardada = leer_ficha_parcial(&meta).ok();
        let datos = fs::metadata(&parcial).map(|m| m.len()).unwrap_or(0);
        let desde = fichero::reanudar_desde(guardada.as_ref(), push, datos);

        if desde == 0 {
            // Sin reanudación: el parcial y su ficha se rehacen.
            let _ = fs::remove_file(&parcial);
            let _ = fs::remove_file(&meta);
            escribir_ficha_parcial(&meta, push)?;
            File::create(&parcial).map_err(|e| {
                RechazoFichero::nuevo("disco", format!("no se pudo crear el parcial: {e}"), "reintenta")
            })?;
        }

        let mut recepcion = Recepcion::nueva(push.clone());
        if desde > 0 {
            // El sha se recalcula sobre lo que ya había: el acuse final cubre
            // el fichero entero, no sólo la mitad nueva.
            let mut f = File::open(&parcial).map_err(|e| {
                RechazoFichero::nuevo("disco", format!("no se pudo abrir el parcial: {e}"), "reintenta")
            })?;
            let mut buf = vec![0u8; 64 * 1024];
            let mut leidos = 0u64;
            loop {
                let n = f.read(&mut buf).map_err(|e| {
                    RechazoFichero::nuevo("disco", format!("no se pudo leer el parcial: {e}"), "reintenta")
                })?;
                if n == 0 {
                    break;
                }
                if recepcion.continuar(&buf[..n]).is_err() {
                    // El parcial creció más de lo que dice la ficha: no sirve.
                    let _ = fs::remove_file(&parcial);
                    let _ = fs::remove_file(&meta);
                    return Err(RechazoFichero::nuevo(
                        "protocolo",
                        "el .parcial no cabe en el Fichero anunciado",
                        "vuelve a enviarlo: se empezará de cero",
                    ));
                }
                leidos += n as u64;
            }
            if leidos != desde {
                // Cambió entre la cuenta y la lectura: se empieza de cero.
                let _ = fs::remove_file(&parcial);
                let _ = fs::remove_file(&meta);
                return Err(RechazoFichero::nuevo(
                    "disco",
                    "el .parcial cambió mientras se reanudaba",
                    "vuelve a enviarlo",
                ));
            }
        }
        let salida = OpenOptions::new()
            .write(true)
            .open(&parcial)
            .map_err(|e| RechazoFichero::nuevo("disco", format!("no se pudo abrir el parcial: {e}"), "reintenta"))?;

        let mut t = Transferencia {
            destino,
            parcial,
            meta,
            ficha: push.clone(),
            recepcion,
            salida: Some(salida),
        };
        if desde == push.tam {
            // El `.parcial` ya estaba entero (corte justo al final): se
            // verifica y se cierra sin mandar un byte más.
            return match t.completar() {
                Ok(Evento::Listo { nombre, version, aviso_version }) => {
                    Ok(Inicio::Completado { nombre, version, aviso_version })
                }
                Ok(_) => Err(RechazoFichero::nuevo(
                    "protocolo",
                    "el .parcial completo no cerró como listo",
                    "vuelve a enviar el Fichero",
                )),
                Err(e) => Err(e),
            };
        }
        Ok(Inicio::Transferir(t, desde))
    }

    /// Acepta un trozo. Fuera de orden es `protocolo` (no se recoloca); el
    /// sha256 que no cuadra al completar tira el `.parcial` y lo dice.
    pub fn aceptar(&mut self, offset: u64, datos: &[u8]) -> Result<Evento, RechazoFichero> {
        let p = match self.recepcion.aceptar(offset, datos) {
            Ok(p) => p,
            Err(fichero::Fallo::FueraDeOrden { esperado, recibido }) => {
                return Err(RechazoFichero::nuevo(
                    "protocolo",
                    format!("trozo en {recibido} cuando tocaba {esperado}"),
                    "vuelve a enviar el Fichero; el .parcial se conserva para reanudar",
                ))
            }
            Err(fichero::Fallo::Pasado { tam, .. }) => {
                return Err(RechazoFichero::nuevo(
                    "protocolo",
                    format!("el trozo se pasa del tamaño anunciado ({tam} B)"),
                    "vuelve a enviar el Fichero",
                ))
            }
            Err(fichero::Fallo::Sha256 { .. }) => {
                self.abortar();
                return Err(RechazoFichero::nuevo(
                    "sha256",
                    "el sha256 del Fichero no cuadra con el anunciado",
                    "vuelve a enviarlo: el .parcial se ha borrado",
                ));
            }
        };

        let Some(f) = self.salida.as_mut() else {
            return Err(RechazoFichero::nuevo(
                "protocolo",
                "la transferencia ya estaba cerrada",
                "vuelve a enviar el Fichero",
            ));
        };
        f.seek(SeekFrom::Start(p.desde)).map_err(|e| {
            RechazoFichero::nuevo("disco", format!("no se pudo posicionar el parcial: {e}"), "reintenta")
        })?;
        f.write_all(datos).map_err(|e| {
            RechazoFichero::nuevo("disco", format!("no se pudo escribir el parcial: {e}"), "comprueba el espacio libre")
        })?;

        if !p.completo {
            return Ok(Evento::Sigue { desde: p.desde, escrito: p.escritos });
        }
        self.finalizar()
    }

    /// Cierra un `.parcial` que ya está completo (reanudación al final):
    /// verifica el sha, valida y renombra, igual que `finalizar` pero sin
    /// escribir nada.
    pub fn completar(&mut self) -> Result<Evento, RechazoFichero> {
        if let Err(fichero::Fallo::Sha256 { .. }) = self.recepcion.verificar() {
            self.abortar();
            return Err(RechazoFichero::nuevo(
                "sha256",
                "el sha256 del Fichero no cuadra con el anunciado",
                "vuelve a enviarlo: el .parcial se ha borrado",
            ));
        }
        self.finalizar()
    }

    /// El sha coincide y el contenido está: se valida con el lector (versión y
    /// forma) **antes** del rename y sólo entonces aparece en la lista.
    fn finalizar(&mut self) -> Result<Evento, RechazoFichero> {
        if let Some(mut f) = self.salida.take() {
            let _ = f.flush();
            let _ = f.sync_all();
        }
        let ruta = self.parcial.to_string_lossy().to_string();
        let (version, aviso_version, hora_inicio_ms) = match crate::gps_reproductor::abrir_fichero(&ruta) {
            Ok((_, resumen)) => {
                let aviso = match compatibilidad(&resumen.version) {
                    Compatibilidad::Igual => None,
                    _ => resumen
                        .avisos
                        .iter()
                        .find(|a| a.contains("incompatibilidad") || a.contains("versión anterior"))
                        .cloned()
                        .or_else(|| {
                            Some(format!(
                                "el fichero declara la versión {}: se lista con aviso",
                                resumen.version
                            ))
                        }),
                };
                (resumen.version, aviso, resumen.hora_inicio_ms)
            }
            Err(r) => {
                // Sin versión o malformado: no se lista y no se deja basura.
                self.abortar();
                let motivo = if r.mensaje.contains("versión") || r.mensaje.contains("version") {
                    "version"
                } else {
                    "contenido"
                };
                return Err(RechazoFichero::nuevo(motivo, r.mensaje, r.que_hacer));
            }
        };
        fs::rename(&self.parcial, &self.destino).map_err(|e| {
            RechazoFichero::nuevo("disco", format!("no se pudo renombrar el parcial: {e}"), "comprueba el espacio y los permisos")
        })?;
        let _ = fs::remove_file(&self.meta);
        // Ficha lateral para que la lista tenga versión y fecha sin escanear
        // el GPX entero (D5: la lista no lee la traza).
        let lateral = lateral_de(&self.destino);
        let _ = fs::write(
            &lateral,
            formato_ficha(self.nombre(), &version, &self.ficha.sha256, self.ficha.tam, hora_inicio_ms),
        );
        Ok(Evento::Listo {
            nombre: self.nombre().to_string(),
            version,
            aviso_version,
        })
    }

    /// Borra el `.parcial` y su ficha (sha que no cuadra, versión rechazada).
    pub fn abortar(&mut self) {
        self.salida = None;
        let _ = fs::remove_file(&self.parcial);
        let _ = fs::remove_file(&self.meta);
    }
}

/// La lista del directorio: sólo `.gpx` (los `.parcial` no se listan), con
/// versión y fecha de la ficha lateral o, si falta, de la cabecera y del
/// `mtime`. Ordenada por fecha descendente (la más reciente arriba).
pub fn listar(dir: &Path) -> Vec<EnLista> {
    let Ok(entradas) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut fuera = Vec::new();
    for e in entradas.flatten() {
        let nombre = e.file_name().to_string_lossy().to_string();
        if !nombre.to_ascii_lowercase().ends_with(EXT) {
            continue;
        }
        let Ok(meta) = e.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let ruta = e.path();
        let lateral = leer_ficha_lateral(&ruta);
        let version = lateral
            .as_ref()
            .map(|f| f.version.clone())
            .filter(|v| !v.is_empty())
            .or_else(|| fichero::version_en_cabecera(&leer_cabeza(&ruta)))
            .unwrap_or_default();
        let fecha_ms = lateral
            .as_ref()
            .map(|f| f.fecha_ms)
            .filter(|ms| *ms > 0)
            .unwrap_or_else(|| mtime_ms(&meta));
        fuera.push(EnLista {
            nombre,
            version,
            fecha_ms,
            tam: meta.len(),
            sha256: lateral.map(|f| f.sha256).unwrap_or_default(),
        });
    }
    fuera.sort_by(|a, b| b.fecha_ms.cmp(&a.fecha_ms).then_with(|| a.nombre.cmp(&b.nombre)));
    fuera
}

/// Una fila concreta, si está en el directorio. Para `session_start` y para
/// que el panel pueda preguntar por un nombre sin listar todo.
pub fn ficha(dir: &Path, nombre: &str) -> Option<EnLista> {
    if !fichero::nombre_valido(nombre) {
        return None;
    }
    listar(dir).into_iter().find(|f| f.nombre == nombre)
}

/// sha256 del Fichero listado. Se calcula sólo cuando hace falta (arrancar),
/// no al listar: 64 MiB de hash por cada refresco de pantalla no es barato.
pub fn sha256_de(dir: &Path, nombre: &str) -> Option<String> {
    if !fichero::nombre_valido(nombre) {
        return None;
    }
    fichero::sha256_fichero(&dir.join(nombre)).ok()
}

/// Descartar definitivamente (D6): borra el Fichero del dispositivo. Si no
/// estaba, es un fallo que el panel tiene que enseñar, no un éxito silencioso.
pub fn descartar(dir: &Path, nombre: &str) -> Result<(), String> {
    if !fichero::nombre_valido(nombre) {
        return Err(format!("«{nombre}» no es un nombre de Fichero válido"));
    }
    let ruta = dir.join(nombre);
    if !ruta.is_file() {
        return Err(format!("«{nombre}» ya no está en el dispositivo"));
    }
    fs::remove_file(&ruta).map_err(|e| format!("no se pudo borrar «{nombre}»: {e}"))?;
    let _ = fs::remove_file(lateral_de(&ruta));
    Ok(())
}

// ── disco: nombres y fichas laterales ──────────────────────────────────────

fn lateral_de(gpx: &Path) -> PathBuf {
    let mut s = gpx.as_os_str().to_os_string();
    s.push(".ficha");
    PathBuf::from(s)
}

#[derive(Clone, Debug)]
struct FichaGuardada {
    version: String,
    sha256: String,
    fecha_ms: i64,
}

fn formato_ficha(nombre: &str, version: &str, sha256: &str, tam: u64, fecha_ms: i64) -> String {
    format!("{FICHA_LATERAL}\n{nombre}\n{version}\n{sha256}\n{tam}\n{fecha_ms}\n")
}

fn leer_ficha_lateral(gpx: &Path) -> Option<FichaGuardada> {
    let texto = fs::read_to_string(lateral_de(gpx)).ok()?;
    parsear_ficha_lateral(&texto)
}

fn parsear_ficha_lateral(texto: &str) -> Option<FichaGuardada> {
    let mut l = texto.lines();
    if l.next()? != FICHA_LATERAL {
        return None;
    }
    // nombre y tamaño se validaron al escribir; para listar sólo hacen falta
    // versión, sha y fecha.
    let _nombre = l.next()?.to_string();
    let version = l.next()?.to_string();
    let sha256 = l.next()?.to_string();
    let _tam: u64 = l.next()?.parse().ok()?;
    let fecha_ms: i64 = l.next()?.parse().ok()?;
    Some(FichaGuardada { version, sha256, fecha_ms })
}

fn escribir_ficha_parcial(meta: &Path, ficha: &Ficha) -> Result<(), RechazoFichero> {
    // El formato de la ficha del parcial es del core (`fichero::cabecera_parcial`):
    // el mismo que decide si un `.parcial` se puede reanudar.
    fs::write(meta, fichero::cabecera_parcial(ficha)).map_err(|e| {
        RechazoFichero::nuevo("disco", format!("no se pudo escribir la ficha del parcial: {e}"), "comprueba el espacio libre")
    })
}

fn leer_ficha_parcial(meta: &Path) -> Result<Ficha, String> {
    let bytes = fs::read(meta).map_err(|e| format!("no se pudo leer la ficha del parcial: {e}"))?;
    let (ficha, _) = fichero::leer_cabecera_parcial(&bytes)?;
    Ok(ficha)
}

/// `Some(version)` si el `.gpx` del disco es el mismo Fichero que anuncia
/// `push` (mismo tamaño y sha): entonces reenviarlo es idempotente.
fn mismo_fichero(ruta: &Path, push: &Ficha) -> Option<String> {
    let meta = fs::metadata(ruta).ok()?;
    if meta.len() != push.tam {
        return None;
    }
    if fichero::sha256_fichero(ruta).ok()? != push.sha256 {
        return None;
    }
    leer_ficha_lateral(ruta)
        .map(|f| f.version)
        .filter(|v| !v.is_empty())
        .or_else(|| fichero::version_en_cabecera(&leer_cabeza(ruta)))
}

fn leer_cabeza(ruta: &Path) -> Vec<u8> {
    let Ok(mut f) = File::open(ruta) else {
        return Vec::new();
    };
    let mut buf = vec![0u8; 64 * 1024];
    let Ok(n) = f.read(&mut buf) else {
        return Vec::new();
    };
    buf.truncate(n);
    buf
}

fn mtime_ms(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use rd_core::enlace::canal::fichero::sha256_lector;

    fn dir_de_prueba(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("navius-ficheros-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn gpx(version: Option<&str>) -> String {
        let cab = match version {
            Some(v) => format!("<metadata><extensions><navius:sim version=\"{v}\" cadence_hz=\"1\"/></extensions></metadata>"),
            None => "<metadata><name>sin versión</name></metadata>".to_string(),
        };
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <gpx version=\"1.1\" xmlns=\"http://www.topografix.com/GPX/1/1\" \
             xmlns:navius=\"https://navius.egpsistemas.com/gpx\">\
             {cab}\
             <trk><name>t</name><trkseg>\
             <trkpt lat=\"40.0\" lon=\"-3.7\"><time>2026-11-26T12:00:00.000Z</time>\
             <extensions><navius:speed mps=\"10.0\"/><navius:acc m=\"4.0\"/><navius:fix ok=\"1\"/></extensions></trkpt>\
             <trkpt lat=\"40.0001\" lon=\"-3.7\"><time>2026-11-26T12:00:01.000Z</time>\
             <extensions><navius:speed mps=\"10.0\"/><navius:acc m=\"4.0\"/><navius:fix ok=\"1\"/></extensions></trkpt>\
             </trkseg></trk></gpx>\n"
        )
    }

    fn ficha_de(nombre: &str, contenido: &str) -> Ficha {
        let bytes = contenido.as_bytes();
        Ficha {
            nombre: nombre.into(),
            tam: bytes.len() as u64,
            sha256: sha256_lector(bytes).unwrap(),
            version_fichero: fichero::version_en_cabecera(bytes).unwrap_or_default(),
        }
    }

    fn empujar(t: &mut Transferencia, contenido: &[u8]) {
        for trozo in contenido.chunks(50) {
            t.aceptar(t.desde(), trozo).unwrap();
        }
    }

    /// Una transferencia completa: `.parcial` + rename tras el sha256, el
    /// fichero aparece en la lista y el `.parcial` desaparece.
    #[test]
    fn un_push_completo_aterriza_y_se_lista() {
        let d = dir_de_prueba("completo");
        let contenido = gpx(Some("1.0"));
        let f = ficha_de("traza.gpx", &contenido);
        let (mut t, desde) = match Transferencia::empezar(&d, &f).unwrap() {
            Inicio::Transferir(t, desde) => (t, desde),
            otro => panic!("{otro:?}"),
        };
        assert_eq!(desde, 0);
        assert!(d.join("traza.gpx.parcial").is_file(), "hay parcial mientras llega");
        assert!(listar(&d).is_empty(), "el parcial no se lista");
        empujar(&mut t, contenido.as_bytes());
        assert!(d.join("traza.gpx").is_file(), "rename al verificar");
        assert!(!d.join("traza.gpx.parcial").exists(), "el parcial no se queda");
        assert!(!d.join("traza.gpx.parcial.meta").exists());
        let lista = listar(&d);
        assert_eq!(lista.len(), 1);
        assert_eq!(lista[0].nombre, "traza.gpx");
        assert_eq!(lista[0].version, "1.0");
        assert_eq!(lista[0].sha256, f.sha256);
        assert!(lista[0].fecha_ms > 0, "la fecha sale de la hora de inicio o del mtime");
        let _ = fs::remove_dir_all(&d);
    }

    /// Reenviar el mismo Fichero es idempotente (no se duplica); reenviar otro
    /// contenido con el mismo nombre deja `nombre (2).gpx`.
    #[test]
    fn reenviar_lo_mismo_no_duplica_y_otro_contenido_no_pisa() {
        let d = dir_de_prueba("idempotente");
        let contenido = gpx(Some("1.0"));
        let f = ficha_de("traza.gpx", &contenido);
        match Transferencia::empezar(&d, &f).unwrap() {
            Inicio::Transferir(mut t, _) => empujar(&mut t, contenido.as_bytes()),
            otro => panic!("{otro:?}"),
        }
        // Segundo envío idéntico: listo sin transferir.
        match Transferencia::empezar(&d, &f).unwrap() {
            Inicio::YaEstaba { nombre, version } => {
                assert_eq!(nombre, "traza.gpx");
                assert_eq!(version, "1.0");
            }
            otro => panic!("debería ser idempotente: {otro:?}"),
        }
        // Otro GPX con el mismo nombre: no se pisa, va a `(2)`.
        let otro = gpx(Some("1.0")).replace("40.0001", "41.0001");
        let f2 = ficha_de("traza.gpx", &otro);
        let nombres = match Transferencia::empezar(&d, &f2).unwrap() {
            Inicio::Transferir(t, _) => t.nombre().to_string(),
            otro => panic!("{otro:?}"),
        };
        assert_eq!(nombres, "traza (2).gpx");
        assert_eq!(listar(&d).len(), 1, "el (2) aún está en parcial, no en la lista");
        assert!(d.join("traza.gpx").is_file(), "el primero no se ha tocado");
        let _ = fs::remove_dir_all(&d);
    }

    /// Corte a mitad: queda `.parcial`; el siguiente push de la MISMA ficha
    /// recibe el offset y termina.
    #[test]
    fn un_corte_reanuda_desde_el_parcial() {
        let d = dir_de_prueba("reanudar");
        let contenido = gpx(Some("1.0"));
        let f = ficha_de("traza.gpx", &contenido);
        let mitad = contenido.len() / 2;
        {
            let (mut t, _) = match Transferencia::empezar(&d, &f).unwrap() {
                Inicio::Transferir(t, desde) => (t, desde),
                otro => panic!("{otro:?}"),
            };
            t.aceptar(0, &contenido.as_bytes()[..mitad]).unwrap();
            // la conexión se cae: se suelta `t` sin finalizar
        }
        assert!(d.join("traza.gpx.parcial").is_file());
        let (mut t, desde) = match Transferencia::empezar(&d, &f).unwrap() {
            Inicio::Transferir(t, desde) => (t, desde),
            otro => panic!("debería reanudar: {otro:?}"),
        };
        assert_eq!(desde as usize, mitad, "el acuse lleva el offset del parcial");
        for trozo in contenido.as_bytes()[mitad..].chunks(50) {
            t.aceptar(t.desde(), trozo).unwrap();
        }
        assert!(d.join("traza.gpx").is_file());
        assert_eq!(listar(&d).len(), 1);
        let _ = fs::remove_dir_all(&d);
    }

    /// Un `.parcial` de otra ficha (mismo nombre, otro sha) no se reanuda.
    #[test]
    fn un_parcial_de_otro_contenido_no_se_reanuda() {
        let d = dir_de_prueba("parcial-ajeno");
        let viejo = gpx(Some("1.0"));
        let nuevo = viejo.replace("40.0001", "42.0001");
        let f_viejo = ficha_de("traza.gpx", &viejo);
        {
            let (mut t, _) = match Transferencia::empezar(&d, &f_viejo).unwrap() {
                Inicio::Transferir(t, desde) => (t, desde),
                otro => panic!("{otro:?}"),
            };
            t.aceptar(0, &viejo.as_bytes()[..10]).unwrap();
        }
        let f_nuevo = ficha_de("traza.gpx", &nuevo);
        let (_, desde) = match Transferencia::empezar(&d, &f_nuevo).unwrap() {
            Inicio::Transferir(t, desde) => (t, desde),
            otro => panic!("{otro:?}"),
        };
        assert_eq!(desde, 0, "otro contenido no es una reanudación");
        let _ = fs::remove_dir_all(&d);
    }

    /// Trozo fuera de orden ⇒ `protocolo`, y el parcial se conserva.
    #[test]
    fn un_trozo_fuera_de_orden_es_protocolo() {
        let d = dir_de_prueba("desorden");
        let contenido = gpx(Some("1.0"));
        let f = ficha_de("traza.gpx", &contenido);
        let (mut t, _) = match Transferencia::empezar(&d, &f).unwrap() {
            Inicio::Transferir(t, desde) => (t, desde),
            otro => panic!("{otro:?}"),
        };
        t.aceptar(0, &contenido.as_bytes()[..10]).unwrap();
        let e = t.aceptar(100, b"x").unwrap_err();
        assert_eq!(e.motivo, "protocolo");
        assert!(d.join("traza.gpx.parcial").is_file(), "el parcial sigue para reanudar");
        let _ = fs::remove_dir_all(&d);
    }

    /// sha256 que no cuadra: se borra el `.parcial` y el acuse lo dice.
    #[test]
    fn un_sha256_que_no_cuadra_borra_el_parcial() {
        let d = dir_de_prueba("sha");
        let contenido = gpx(Some("1.0"));
        let mut f = ficha_de("traza.gpx", &contenido);
        f.sha256 = "0".repeat(64);
        let (mut t, _) = match Transferencia::empezar(&d, &f).unwrap() {
            Inicio::Transferir(t, desde) => (t, desde),
            otro => panic!("{otro:?}"),
        };
        let e = t.aceptar(0, contenido.as_bytes()).unwrap_err();
        assert_eq!(e.motivo, "sha256");
        assert!(!d.join("traza.gpx.parcial").exists(), "no queda basura");
        assert!(!d.join("traza.gpx.parcial.meta").exists());
        assert!(listar(&d).is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    /// Sin versión se rechaza al cerrar (el `<metadata>` puede ir detrás, así
    /// que no se decide al empezar): no se lista y no queda basura.
    #[test]
    fn un_fichero_sin_version_se_rechaza_al_cerrar() {
        let d = dir_de_prueba("sin-version");
        let contenido = gpx(None);
        let f = ficha_de("sin.gpx", &contenido);
        let (mut t, _) = match Transferencia::empezar(&d, &f).unwrap() {
            Inicio::Transferir(t, desde) => (t, desde),
            otro => panic!("{otro:?}"),
        };
        let e = t.aceptar(0, contenido.as_bytes()).unwrap_err();
        assert_eq!(e.motivo, "version");
        assert!(!d.join("sin.gpx").exists());
        assert!(!d.join("sin.gpx.parcial").exists());
        assert!(listar(&d).is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    /// La lista es el directorio: ordena por fecha descendente, ignora
    /// `.parcial` y el descarte borra de verdad (D6).
    #[test]
    fn la_lista_es_el_directorio_y_descartar_borra() {
        let d = dir_de_prueba("lista");
        assert!(listar(&d).is_empty());
        for (nombre, version) in [("viejo.gpx", "1.0"), ("nuevo.gpx", "1.0")] {
            let contenido = gpx(Some(version));
            let f = ficha_de(nombre, &contenido);
            match Transferencia::empezar(&d, &f).unwrap() {
                Inicio::Transferir(mut t, _) => empujar(&mut t, contenido.as_bytes()),
                otro => panic!("{otro:?}"),
            }
        }
        // La ficha lateral del viejo apunta una hora anterior: la lista la usa.
        let lateral = lateral_de(&d.join("viejo.gpx"));
        let f = leer_ficha_lateral(&d.join("viejo.gpx")).unwrap();
        fs::write(
            &lateral,
            formato_ficha("viejo.gpx", &f.version, &f.sha256, 0, 1_000),
        )
        .unwrap();
        fs::write(d.join("basura.gpx.parcial"), b"x").unwrap();
        let l = listar(&d);
        assert_eq!(l.len(), 2, "el .parcial no es lista");
        assert_eq!(l[0].nombre, "nuevo.gpx");
        assert_eq!(l[1].nombre, "viejo.gpx");
        assert!(descartar(&d, "viejo.gpx").is_ok());
        assert!(!d.join("viejo.gpx").exists());
        assert!(!lateral.exists(), "la ficha lateral se va con el Fichero");
        assert_eq!(listar(&d).len(), 1);
        assert!(descartar(&d, "no-existe.gpx").is_err(), "descartar lo que no está se dice");
        let _ = fs::remove_dir_all(&d);
    }

    /// `ficha()` y `sha256_de()` son lo que consulta `session_start`: el
    /// nombre solo no basta y el hash se calcula al arrancar, no al listar.
    #[test]
    fn la_ficha_y_el_hash_se_piden_por_nombre() {
        let d = dir_de_prueba("ficha");
        let contenido = gpx(Some("1.0"));
        let f = ficha_de("traza.gpx", &contenido);
        match Transferencia::empezar(&d, &f).unwrap() {
            Inicio::Transferir(mut t, _) => empujar(&mut t, contenido.as_bytes()),
            otro => panic!("{otro:?}"),
        }
        let fila = ficha(&d, "traza.gpx").expect("está");
        assert_eq!(fila.version, "1.0");
        assert_eq!(sha256_de(&d, "traza.gpx").as_deref(), Some(f.sha256.as_str()));
        assert!(sha256_de(&d, "../traza.gpx").is_none(), "no se sale del directorio");
        assert!(ficha(&d, "no.gpx").is_none());
        let _ = fs::remove_dir_all(&d);
    }

    /// Dos GPX distintos con el mismo nombre pero contenido distinto se
    /// distinguen por sha, que es lo que decide la reanudación y la
    /// idempotencia (no el nombre).
    #[test]
    fn el_mismo_nombre_con_otro_contenido_no_es_el_mismo_fichero() {
        let a = gpx(Some("1.0"));
        let b = a.replace("40.0001", "43.0001");
        let fa = ficha_de("traza.gpx", &a);
        let fb = ficha_de("traza.gpx", &b);
        assert_eq!(fa.nombre, fb.nombre);
        assert_ne!(fa.sha256, fb.sha256);
        assert!(!fa.coincide(&fb));
    }
}
