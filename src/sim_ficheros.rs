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
    self, motivo, Ficha, Recepcion, RechazoFichero, EXT,
};
#[cfg(test)]
use rd_core::enlace::canal::fichero::NOMBRE_MAX;

/// Subdirectorio de datos donde aterrizan los Ficheros. El mismo sitio que
/// fija `main.rs` para el resto de datos (`~/.local/share/navius`).
pub const SUBDIR: &str = "ficheros_sim";

/// Cabecera de la ficha lateral de un `.gpx` ya listado.
const FICHA_LATERAL: &str = "NAVIUS-FICHA 1";

/// Motivos de rechazo que **sólo** existen en el teléfono (los del núcleo están
/// en [`motivo`] y se usan desde ahí, para que renombrar uno no deje al armazón
/// mirando una cadena que ya nadie emite).
///
/// Hay otra conexión con una transferencia abierta **de ese mismo nombre**: los
/// dos escribirían el mismo `.parcial` y los trozos se intercalarían.
pub const MOTIVO_ABIERTA: &str = "abierta";
/// El contenido se verificó pero el lector del Fichero (3.1) no lo acepta.
pub const MOTIVO_CONTENIDO: &str = "contenido";
/// El Fichero no declara versión o la declara mal: no se lista (matriz de la
/// 3.2, «Versión»).
pub const MOTIVO_VERSION: &str = "version";
/// No se pudo escribir o mover en el disco del dispositivo.
pub const MOTIVO_DISCO: &str = "disco";

/// Un `.parcial` sin su `.gpx` es una transferencia que no llegó. No se lista
/// (la lista es de `.gpx`) y `descartar` exige `.gpx`, así que sin una limpieza
/// se queda invisible e imborrable para siempre. Se borra sólo cuando es
/// viejo: mientras la transferencia vive, el `.parcial` también está sin `.gpx`.
pub const EDAD_HUERFANO_MS: i64 = 24 * 60 * 60 * 1000;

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
/// Sin versión conocida no hay aviso que dar: `compatibilidad("")` es
/// «malformada» y anunciar un aviso por un dato que no se tiene es ruido.
pub fn aviso_de_version(version: &str) -> Option<String> {
    if version.trim().is_empty() {
        return None;
    }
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
    ///
    /// `abiertas` son los nombres que **otras** conexiones están transfiriendo
    /// ahora mismo. Hace falta porque el `.parcial` se nombra por el destino y
    /// no por la conexión: dos conexiones con el mismo nombre escribirían el
    /// mismo fichero y los trozos se intercalarían (el sha no cuadraría nunca).
    pub fn empezar(
        dir: &Path,
        push: &Ficha,
        abiertas: &[String],
    ) -> Result<Inicio, RechazoFichero> {
        push.validar()?;
        fs::create_dir_all(dir).map_err(|e| {
            RechazoFichero::nuevo(
                MOTIVO_DISCO,
                format!("no se pudo crear «{}»: {e}", dir.display()),
                "comprueba el espacio y los permisos de ~/.local/share/navius",
            )
        })?;
        // Un `.parcial` es por nombre, no por conexión: si otra conexión está
        // escribiendo este mismo nombre, la segunda se rechaza en vez de
        // intercalar trozos.
        if abiertas.iter().any(|a| a == &push.nombre) {
            return Err(RechazoFichero::nuevo(
                MOTIVO_ABIERTA,
                format!(
                    "hay una transferencia abierta con el nombre «{}»",
                    push.nombre
                ),
                "espera a su acuse o vuelve a enviarlo con otro nombre",
            ));
        }

        // Ningún nombre se pisa (D3): si el mismo contenido ya está, es
        // idempotente; si es otro, se busca `nombre (n).gpx`.
        let mut ocupados = gpx_ocupados(dir);
        // Un nombre que **otra** conexión está escribiendo tampoco está libre:
        // su `.parcial` es de ese nombre, y aterrizar ahí sería intercalar
        // trozos con la otra transferencia (el caso del `(2)` abierto: el
        // nombre base está ocupado por otro contenido, así que este envío
        // buscaría el `(2)` y es justo el que otro está rellenando).
        for abierta in abiertas {
            if !ocupados.iter().any(|o| o == abierta) {
                ocupados.push(abierta.clone());
            }
        }
        // Primero el nombre original: si ya está con el mismo contenido, el
        // segundo envío es idempotente aunque haya un `(2)` de otro fichero.
        let original = dir.join(&push.nombre);
        if original.is_file() {
            if let Some(version) = mismo_fichero(&original, push) {
                return Ok(Inicio::YaEstaba {
                    nombre: push.nombre.clone(),
                    version,
                });
            }
        }
        // Si el original es otro contenido se busca un nombre libre. **Una**
        // llamada y no un bucle: `nombre_libre` ya recorre los números con su
        // propio tope y aquí se comprueba que el elegido quepa. Un bucle que
        // vuelve a preguntar cuando la respuesta no avanza gira para siempre, y
        // esto corre en el hilo de QML.
        let nombre = siguiente_nombre_libre(&push.nombre, &ocupados).ok_or_else(|| {
            RechazoFichero::nuevo(
                motivo::NOMBRE,
                format!(
                    "no queda un nombre libre que quepa para «{}» en el dispositivo",
                    push.nombre
                ),
                "acorta el nombre del Fichero o descarta alguno antes de seguir enviando",
            )
        })?;
        // Cinturón y tirantes: `ocupados` ya lleva los nombres abiertos, así que
        // esto no debería dispararse; si algún día se cambia la búsqueda, la
        // transferencia se rechaza en vez de escribir el `.parcial` de otra.
        if abiertas.iter().any(|a| a == &nombre) {
            return Err(RechazoFichero::nuevo(
                MOTIVO_ABIERTA,
                format!("hay una transferencia abierta con el nombre «{nombre}»"),
                "espera a su acuse o vuelve a enviarlo con otro nombre",
            ));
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
                RechazoFichero::nuevo(MOTIVO_DISCO, format!("no se pudo crear el parcial: {e}"), "reintenta")
            })?;
        }

        let mut recepcion = Recepcion::nueva(push.clone());
        if desde > 0 {
            // El sha se recalcula sobre lo que ya había: el acuse final cubre
            // el fichero entero, no sólo la mitad nueva.
            let mut f = File::open(&parcial).map_err(|e| {
                RechazoFichero::nuevo(MOTIVO_DISCO, format!("no se pudo abrir el parcial: {e}"), "reintenta")
            })?;
            let mut buf = vec![0u8; 64 * 1024];
            let mut leidos = 0u64;
            loop {
                let n = f.read(&mut buf).map_err(|e| {
                    RechazoFichero::nuevo(MOTIVO_DISCO, format!("no se pudo leer el parcial: {e}"), "reintenta")
                })?;
                if n == 0 {
                    break;
                }
                if recepcion.continuar(&buf[..n]).is_err() {
                    // El parcial creció más de lo que dice la ficha: no sirve.
                    let _ = fs::remove_file(&parcial);
                    let _ = fs::remove_file(&meta);
                    return Err(RechazoFichero::nuevo(
                        motivo::PROTOCOLO,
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
                    MOTIVO_DISCO,
                    "el .parcial cambió mientras se reanudaba",
                    "vuelve a enviarlo",
                ));
            }
        }
        let salida = OpenOptions::new()
            .write(true)
            .open(&parcial)
            .map_err(|e| RechazoFichero::nuevo(MOTIVO_DISCO, format!("no se pudo abrir el parcial: {e}"), "reintenta"))?;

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
                    motivo::PROTOCOLO,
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
                    motivo::PROTOCOLO,
                    format!("trozo en {recibido} cuando tocaba {esperado}"),
                    "vuelve a enviar el Fichero; el .parcial se conserva para reanudar",
                ))
            }
            Err(fichero::Fallo::Pasado { tam, .. }) => {
                return Err(RechazoFichero::nuevo(
                    motivo::PROTOCOLO,
                    format!("el trozo se pasa del tamaño anunciado ({tam} B)"),
                    "vuelve a enviar el Fichero",
                ))
            }
            Err(fichero::Fallo::Sha256 { .. }) => {
                self.abortar();
                return Err(RechazoFichero::nuevo(
                    motivo::SHA256,
                    "el sha256 del Fichero no cuadra con el anunciado",
                    "vuelve a enviarlo: el .parcial se ha borrado",
                ));
            }
        };

        let Some(f) = self.salida.as_mut() else {
            return Err(RechazoFichero::nuevo(
                motivo::PROTOCOLO,
                "la transferencia ya estaba cerrada",
                "vuelve a enviar el Fichero",
            ));
        };
        f.seek(SeekFrom::Start(p.desde)).map_err(|e| {
            RechazoFichero::nuevo(MOTIVO_DISCO, format!("no se pudo posicionar el parcial: {e}"), "reintenta")
        })?;
        f.write_all(datos).map_err(|e| {
            RechazoFichero::nuevo(MOTIVO_DISCO, format!("no se pudo escribir el parcial: {e}"), "comprueba el espacio libre")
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
                motivo::SHA256,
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
                let razon = if r.mensaje.contains("versión") || r.mensaje.contains("version") {
                    MOTIVO_VERSION
                } else {
                    MOTIVO_CONTENIDO
                };
                return Err(RechazoFichero::nuevo(razon, r.mensaje, r.que_hacer));
            }
        };
        // D3 se comprobó al empezar y han podido pasar minutos: se re-comprueba
        // justo antes del `rename`, que pisa sin preguntar. Si el nombre
        // apareció mientras llegaba, el contenido no se tira: se busca otro
        // libre y el acuse lleva el que de verdad quedó.
        if self.destino.exists() {
            let dir = self
                .destino
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| PathBuf::from("."));
            let actual = self.nombre().to_string();
            let mut ocupados = gpx_ocupados(&dir);
            ocupados.push(actual.clone());
            match siguiente_nombre_libre(&actual, &ocupados) {
                Some(nuevo) => {
                    eprintln!(
                        "[ficheros] «{actual}» apareció durante la transferencia: aterriza como «{nuevo}»"
                    );
                    self.destino = self.destino.with_file_name(&nuevo);
                }
                None => {
                    self.abortar();
                    return Err(RechazoFichero::nuevo(
                        motivo::NOMBRE,
                        format!(
                            "«{actual}» apareció durante la transferencia y no queda otro nombre"
                        ),
                        "descarta algún Fichero y vuelve a enviarlo",
                    ));
                }
            }
        }
        fs::rename(&self.parcial, &self.destino).map_err(|e| {
            RechazoFichero::nuevo(MOTIVO_DISCO, format!("no se pudo renombrar el parcial: {e}"), "comprueba el espacio y los permisos")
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
///
/// Antes de leer se limpian los `.parcial` huérfanos y viejos: es el único
/// momento en que el directorio se relee (D5: sin watcher ni sondeo), y así la
/// basura de una transferencia que no llegó no se queda invisible para siempre.
pub fn listar(dir: &Path) -> Vec<EnLista> {
    let _ = limpiar_huerfanos(dir, ahora_ms(), EDAD_HUERFANO_MS);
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

/// La ruta absoluta de un Fichero listado, si sigue en el directorio.
///
/// QML no compone rutas a mano (el directorio y el nombre válido son de aquí):
/// la lista y el panel piden la ruta y, si viene vacía, el Fichero ya no está.
/// No lista el directorio: es una pregunta por un nombre, para un toque.
pub fn ruta(dir: &Path, nombre: &str) -> Option<PathBuf> {
    if !fichero::nombre_valido(nombre) {
        return None;
    }
    let ruta = dir.join(nombre);
    ruta.is_file().then_some(ruta)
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

/// Los `.gpx` que hay en `dir`, ordenados. Es la lista de nombres ocupados para
/// no pisar ninguno (D3).
fn gpx_ocupados(dir: &Path) -> Vec<String> {
    let mut ocupados: Vec<String> = fs::read_dir(dir)
        .map(|entradas| {
            entradas
                .flatten()
                .filter_map(|e| e.file_name().to_str().map(str::to_string))
                .filter(|n| n.to_ascii_lowercase().ends_with(EXT))
                .collect()
        })
        .unwrap_or_default();
    ocupados.sort();
    ocupados
}

/// Siguiente nombre libre a partir de `base`, contando `ocupados`. `None` si no
/// queda ninguno **que quepa**: al abultarse (`nombre (2).gpx`), un nombre de
/// 120 caracteres se pasa de [`NOMBRE_MAX`], y entonces `ficha`, `sha256_de` y
/// `descartar` lo rechazarían siempre — se listaría y no se podría tocar.
fn siguiente_nombre_libre(base: &str, ocupados: &[String]) -> Option<String> {
    let candidato = fichero::nombre_libre(base, ocupados)?;
    if !fichero::nombre_valido(&candidato) {
        return None;
    }
    Some(candidato)
}

/// Limpia los `.parcial` y `.parcial.meta` que no tienen `.gpx` homónimo y son
/// más viejos que `edad_ms`. Devuelve cuántos borró.
///
/// Una transferencia en curso **también** tiene `.parcial` sin `.gpx`, así que
/// la edad es la que distingue la basura de lo que está a medias: por eso el
/// plazo se pasa (y se puede probar con un `ahora` de mentira) en vez de
/// llevarlo dentro.
pub fn limpiar_huerfanos(dir: &Path, ahora: i64, edad_ms: i64) -> usize {
    let Ok(entradas) = fs::read_dir(dir) else {
        return 0;
    };
    let mut borrados = 0;
    for e in entradas.flatten() {
        let nombre = e.file_name().to_string_lossy().to_string();
        let base = match nombre.strip_suffix(".parcial.meta") {
            Some(b) => b,
            None => match nombre.strip_suffix(".parcial") {
                Some(b) => b,
                None => continue,
            },
        };
        if base.is_empty() || dir.join(base).exists() {
            continue;
        }
        let Ok(meta) = e.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        if ahora.saturating_sub(mtime_ms(&meta)) < edad_ms {
            continue;
        }
        if fs::remove_file(e.path()).is_ok() {
            eprintln!("[ficheros] huérfano borrado: {nombre} (sin «{base}»)");
            borrados += 1;
        }
    }
    borrados
}

fn ahora_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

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
    // La versión sale del `<metadata>` del GPX, que es dato de fuera: se le
    // quitan los controles y se acota igual que hace el núcleo con la cabecera
    // del `.parcial` (`fichero::cabecera_parcial`). Un `\n` aquí no rompe una
    // cabecera: parte **esta** ficha en dos y se pierde entera sin aviso, con lo
    // que la lista se queda sin versión y sin fecha.
    let version: String = version.chars().filter(|c| !c.is_control()).take(64).collect();
    format!("{FICHA_LATERAL}\n{nombre}\n{version}\n{sha256}\n{tam}\n{fecha_ms}\n")
}

/// La ficha lateral sólo vale para **su** `.gpx`: el nombre escrito dentro tiene
/// que ser el del fichero. Si no coincide (una copia, un rename a mano, una
/// ficha vieja que quedó al lado), publicaría la versión, el sha y la fecha de
/// otro contenido, que es peor que no saber nada.
fn leer_ficha_lateral(gpx: &Path) -> Option<FichaGuardada> {
    let nombre = gpx.file_name()?.to_str()?;
    let texto = fs::read_to_string(lateral_de(gpx)).ok()?;
    parsear_ficha_lateral(&texto, nombre)
}

fn parsear_ficha_lateral(texto: &str, nombre: &str) -> Option<FichaGuardada> {
    let mut l = texto.lines();
    if l.next()? != FICHA_LATERAL {
        return None;
    }
    if l.next()? != nombre {
        return None;
    }
    let version = l.next()?.to_string();
    let sha256 = l.next()?.to_string();
    // El tamaño se validó al escribir; para listar sólo hacen falta versión,
    // sha y fecha.
    let _tam: u64 = l.next()?.parse().ok()?;
    let fecha_ms: i64 = l.next()?.parse().ok()?;
    Some(FichaGuardada { version, sha256, fecha_ms })
}

fn escribir_ficha_parcial(meta: &Path, ficha: &Ficha) -> Result<(), RechazoFichero> {
    // El formato de la ficha del parcial es del core (`fichero::cabecera_parcial`):
    // el mismo que decide si un `.parcial` se puede reanudar.
    fs::write(meta, fichero::cabecera_parcial(ficha)).map_err(|e| {
        RechazoFichero::nuevo(MOTIVO_DISCO, format!("no se pudo escribir la ficha del parcial: {e}"), "comprueba el espacio libre")
    })
}

fn leer_ficha_parcial(meta: &Path) -> Result<Ficha, String> {
    let bytes = fs::read(meta).map_err(|e| format!("no se pudo leer la ficha del parcial: {e}"))?;
    let (ficha, _) = fichero::leer_cabecera_parcial(&bytes)?;
    Ok(ficha)
}

/// `Some(version)` si el `.gpx` del disco es el mismo Fichero que anuncia
/// `push` (mismo tamaño y sha): entonces reenviarlo es idempotente.
///
/// El sha se compara **antes** que la versión, y no saber la versión no lo
/// convierte en otro fichero: la lateral puede faltar y el `<metadata>` puede ir
/// detrás del `trk`. Antes se devolvía `None` en ese caso y un contenido
/// idéntico se duplicaba como `nombre (2).gpx`, rompiendo la idempotencia de D3
/// justo cuando no había ficha lateral que leer.
fn mismo_fichero(ruta: &Path, push: &Ficha) -> Option<String> {
    let meta = fs::metadata(ruta).ok()?;
    if meta.len() != push.tam {
        return None;
    }
    if fichero::sha256_fichero(ruta).ok()? != push.sha256 {
        return None;
    }
    Some(
        leer_ficha_lateral(ruta)
            .map(|f| f.version)
            .filter(|v| !v.is_empty())
            .or_else(|| fichero::version_en_cabecera(&leer_cabeza(ruta)))
            .unwrap_or_default(),
    )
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
pub(crate) mod pruebas {
    use super::*;
    use rd_core::enlace::canal::fichero::sha256_lector;

    /// Molde de las pruebas con disco: un directorio vacío y único por prueba.
    /// Es `pub(crate)` porque `sim_canal` también lo usa para probar el arranque
    /// local contra un directorio de verdad (no contra booleanos a mano).
    pub(crate) fn dir_de_prueba(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("navius-ficheros-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    pub(crate) fn gpx(version: Option<&str>) -> String {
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

    pub(crate) fn ficha_de(nombre: &str, contenido: &str) -> Ficha {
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
        let (mut t, desde) = match Transferencia::empezar(&d, &f, &[]).unwrap() {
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
        match Transferencia::empezar(&d, &f, &[]).unwrap() {
            Inicio::Transferir(mut t, _) => empujar(&mut t, contenido.as_bytes()),
            otro => panic!("{otro:?}"),
        }
        // Segundo envío idéntico: listo sin transferir.
        match Transferencia::empezar(&d, &f, &[]).unwrap() {
            Inicio::YaEstaba { nombre, version } => {
                assert_eq!(nombre, "traza.gpx");
                assert_eq!(version, "1.0");
            }
            otro => panic!("debería ser idempotente: {otro:?}"),
        }
        // Otro GPX con el mismo nombre: no se pisa, va a `(2)`.
        let otro = gpx(Some("1.0")).replace("40.0001", "41.0001");
        let f2 = ficha_de("traza.gpx", &otro);
        let nombres = match Transferencia::empezar(&d, &f2, &[]).unwrap() {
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
            let (mut t, _) = match Transferencia::empezar(&d, &f, &[]).unwrap() {
                Inicio::Transferir(t, desde) => (t, desde),
                otro => panic!("{otro:?}"),
            };
            t.aceptar(0, &contenido.as_bytes()[..mitad]).unwrap();
            // la conexión se cae: se suelta `t` sin finalizar
        }
        assert!(d.join("traza.gpx.parcial").is_file());
        let (mut t, desde) = match Transferencia::empezar(&d, &f, &[]).unwrap() {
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
            let (mut t, _) = match Transferencia::empezar(&d, &f_viejo, &[]).unwrap() {
                Inicio::Transferir(t, desde) => (t, desde),
                otro => panic!("{otro:?}"),
            };
            t.aceptar(0, &viejo.as_bytes()[..10]).unwrap();
        }
        let f_nuevo = ficha_de("traza.gpx", &nuevo);
        let (_, desde) = match Transferencia::empezar(&d, &f_nuevo, &[]).unwrap() {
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
        let (mut t, _) = match Transferencia::empezar(&d, &f, &[]).unwrap() {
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
        let (mut t, _) = match Transferencia::empezar(&d, &f, &[]).unwrap() {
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
        let (mut t, _) = match Transferencia::empezar(&d, &f, &[]).unwrap() {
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
            match Transferencia::empezar(&d, &f, &[]).unwrap() {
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
        match Transferencia::empezar(&d, &f, &[]).unwrap() {
            Inicio::Transferir(mut t, _) => empujar(&mut t, contenido.as_bytes()),
            otro => panic!("{otro:?}"),
        }
        let fila = ficha(&d, "traza.gpx").expect("está");
        assert_eq!(fila.version, "1.0");
        assert_eq!(sha256_de(&d, "traza.gpx").as_deref(), Some(f.sha256.as_str()));
        assert!(sha256_de(&d, "../traza.gpx").is_none(), "no se sale del directorio");
        assert!(ficha(&d, "no.gpx").is_none());
        // La ruta que pide QML para arrancar: la del listado, y sólo si sigue
        // ahí. Un nombre que se sale o un Fichero ya descartado, `None`.
        assert_eq!(ruta(&d, "traza.gpx"), Some(d.join("traza.gpx")));
        assert!(ruta(&d, "no.gpx").is_none());
        assert!(ruta(&d, "../traza.gpx").is_none(), "no se sale del directorio");
        assert!(descartar(&d, "traza.gpx").is_ok());
        assert!(ruta(&d, "traza.gpx").is_none(), "descartado no hay a dónde ir");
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

    /// Dos conexiones con el mismo nombre no escriben el mismo `.parcial`: la
    /// segunda se rechaza (los trozos se intercalarían y el sha no cuadraría
    /// nunca).
    #[test]
    fn un_segundo_push_sobre_un_nombre_abierto_se_rechaza() {
        let d = dir_de_prueba("abierta");
        let contenido = gpx(Some("1.0"));
        let f = ficha_de("traza.gpx", &contenido);
        let abiertas = vec!["traza.gpx".to_string()];
        let e = Transferencia::empezar(&d, &f, &abiertas).unwrap_err();
        assert_eq!(e.motivo, MOTIVO_ABIERTA);
        assert!(e.mensaje.contains("traza.gpx"), "{}", e.mensaje);
        assert!(!d.join("traza.gpx.parcial").exists(), "no se abre nada");
        let _ = fs::remove_dir_all(&d);
    }

    /// El caso que se escapa a la comprobación por el nombre base: éste está
    /// ocupado por otro contenido, así que el envío buscaría el `(2)` — y es
    /// justo el que otra conexión está rellenando. Tampoco se aterriza ahí: se
    /// busca el siguiente libre.
    #[test]
    fn el_nombre_libre_tampoco_es_uno_que_otra_conexion_escribe() {
        let d = dir_de_prueba("abierta-2");
        let contenido = gpx(Some("1.0"));
        // El nombre base está en el disco con otro contenido: tocaría el `(2)`.
        fs::write(d.join("traza.gpx"), b"el otro").unwrap();
        let f = ficha_de("traza.gpx", &contenido);
        let abiertas = vec!["traza (2).gpx".to_string()];
        let nombre = match Transferencia::empezar(&d, &f, &abiertas).unwrap() {
            Inicio::Transferir(t, desde) => {
                assert_eq!(desde, 0);
                t.nombre().to_string()
            }
            otro => panic!("{otro:?}"),
        };
        assert_eq!(nombre, "traza (3).gpx", "el (2) lo está escribiendo otra conexión");
        assert!(d.join("traza (3).gpx.parcial").is_file(), "el parcial va al nombre elegido");
        assert!(!d.join("traza (2).gpx.parcial").exists(), "no se toca el parcial ajeno");
        assert!(!d.join("traza.gpx.parcial").exists(), "ni se abre uno para el nombre ocupado");
        assert_eq!(fs::read(d.join("traza.gpx")).unwrap(), b"el otro");
        let _ = fs::remove_dir_all(&d);
    }

    /// Un nombre que ya está al tope (120) y que al abultarse se pasa no se    /// acepta: se listaría y `ficha`/`descartar` lo rechazarían siempre. Se dice
    /// qué hacer (acortar) en vez de dejar un fichero inmanejable.
    #[test]
    fn un_nombre_que_no_cabe_al_abultarse_se_rechaza() {
        let d = dir_de_prueba("nombre-largo");
        let largo = format!("{}.gpx", "x".repeat(NOMBRE_MAX - EXT.len()));
        assert!(fichero::nombre_valido(&largo));
        // El nombre está ocupado por otro contenido: habría que abultarlo.
        fs::write(d.join(&largo), b"otro").unwrap();
        let contenido = gpx(Some("1.0"));
        let f = ficha_de(&largo, &contenido);
        let e = Transferencia::empezar(&d, &f, &[]).unwrap_err();
        assert_eq!(e.motivo, motivo::NOMBRE);
        assert!(e.que_hacer.contains("acorta"), "{}", e.que_hacer);
        let _ = fs::remove_dir_all(&d);
    }

    /// Si el nombre aparece **durante** la transferencia, el `rename` no lo
    /// pisa: se aterriza en el siguiente libre y el acuse lo dice.
    #[test]
    fn un_gpx_que_aparece_durante_la_transferencia_no_se_pisa() {
        let d = dir_de_prueba("rename");
        let contenido = gpx(Some("1.0"));
        let f = ficha_de("traza.gpx", &contenido);
        let (mut t, _) = match Transferencia::empezar(&d, &f, &[]).unwrap() {
            Inicio::Transferir(t, desde) => (t, desde),
            otro => panic!("{otro:?}"),
        };
        t.aceptar(0, &contenido.as_bytes()[..20]).unwrap();
        // Otro proceso deja un `traza.gpx` mientras llega el resto.
        fs::write(d.join("traza.gpx"), b"el que llego antes").unwrap();
        let resto = &contenido.as_bytes()[20..];
        let ev = t.aceptar(20, resto).unwrap();
        let Evento::Listo { nombre, .. } = ev else {
            panic!("debía cerrar: {ev:?}")
        };
        assert_eq!(nombre, "traza (2).gpx", "no se pisa el que apareció");
        assert_eq!(fs::read(d.join("traza.gpx")).unwrap(), b"el que llego antes");
        assert_eq!(fs::read(d.join("traza (2).gpx")).unwrap(), contenido.as_bytes());
        assert_eq!(listar(&d).len(), 2);
        let _ = fs::remove_dir_all(&d);
    }

    /// Los `.parcial`/`.parcial.meta` sin su `.gpx` se borran cuando son
    /// viejos: si no, no se listan y `descartar` no los toca, así que se quedan
    /// en el disco para siempre. Los de una transferencia en curso (frescos) se
    /// respetan, y un `.parcial` con su `.gpx` tampoco es basura.
    #[test]
    fn los_parciales_huerfanos_y_viejos_se_limpian() {
        let d = dir_de_prueba("huerfanos");
        fs::write(d.join("perdido.gpx.parcial"), b"basura").unwrap();
        fs::write(d.join("perdido.gpx.parcial.meta"), b"basura").unwrap();
        fs::write(d.join("vivo.gpx"), b"<gpx/>").unwrap();
        fs::write(d.join("vivo.gpx.parcial"), b"resto").unwrap();
        fs::write(d.join("encurso.gpx.parcial"), b"a medias").unwrap();

        // Con la hora de ahora no se toca nada: puede haber una transferencia
        // viva (la del `.parcial` sin `.gpx` es exactamente eso).
        assert_eq!(limpiar_huerfanos(&d, ahora_ms(), EDAD_HUERFANO_MS), 0);
        assert_eq!(listar(&d).len(), 1, "la lista no limpia lo fresco");
        assert!(d.join("encurso.gpx.parcial").is_file());

        // Un día después, lo que no tiene `.gpx` homónimo se va (también el
        // `encurso`: se le acabó el plazo). El `.parcial` de un fichero que sí
        // está no se toca: es la cabecera de una reanudación, no basura.
        let dentro_de_un_dia = ahora_ms() + EDAD_HUERFANO_MS;
        assert_eq!(limpiar_huerfanos(&d, dentro_de_un_dia, EDAD_HUERFANO_MS), 3);
        assert!(!d.join("perdido.gpx.parcial").exists());
        assert!(!d.join("perdido.gpx.parcial.meta").exists());
        assert!(!d.join("encurso.gpx.parcial").exists());
        assert!(d.join("vivo.gpx.parcial").is_file(), "su .gpx existe");
        assert!(d.join("vivo.gpx").is_file());
        let _ = fs::remove_dir_all(&d);
    }

    /// La ficha lateral lleva la versión del `<metadata>`, que es dato de
    /// fuera: se sanea al escribir (un `\n` partiría la ficha) y sólo vale para
    /// **su** `.gpx` (si el nombre no coincide, no se publica nada de ella).
    #[test]
    fn la_ficha_lateral_sanea_y_solo_vale_para_su_gpx() {
        let d = dir_de_prueba("lateral");
        let contenido = gpx(Some("1.0"));
        fs::write(d.join("traza.gpx"), &contenido).unwrap();
        fs::write(
            lateral_de(&d.join("traza.gpx")),
            formato_ficha("traza.gpx", "1.0\n2.0", &"a".repeat(64), 10, 5),
        )
        .unwrap();
        let f = leer_ficha_lateral(&d.join("traza.gpx")).expect("la ficha se lee entera");
        assert_eq!(f.version, "1.02.0", "el salto no parte la ficha");
        assert_eq!(f.fecha_ms, 5);

        // La ficha de otro nombre no se usa aunque esté al lado.
        fs::write(
            lateral_de(&d.join("traza.gpx")),
            formato_ficha("otra.gpx", "9.9", &"b".repeat(64), 10, 5),
        )
        .unwrap();
        assert!(leer_ficha_lateral(&d.join("traza.gpx")).is_none());
        let fila = &listar(&d)[0];
        assert_eq!(fila.version, "1.0", "sin ficha buena, la cabecera");
        assert_eq!(fila.sha256, "", "y sin sha inventado");
        let _ = fs::remove_dir_all(&d);
    }

    /// El mismo contenido sin versión conocida **es** el mismo fichero: se
    /// compara el sha antes que la versión. Antes se devolvía «otro» y se
    /// duplicaba como `nombre (2).gpx` justo cuando faltaba la ficha lateral.
    #[test]
    fn el_mismo_contenido_sin_version_conocida_no_se_duplica() {
        let d = dir_de_prueba("sin-version");
        let contenido = gpx(None);
        let f = ficha_de("traza.gpx", &contenido);
        fs::write(d.join("traza.gpx"), &contenido).unwrap();
        assert_eq!(mismo_fichero(&d.join("traza.gpx"), &f), Some(String::new()));
        assert_eq!(aviso_de_version(""), None, "sin versión no hay aviso que dar");
        match Transferencia::empezar(&d, &f, &[]).unwrap() {
            Inicio::YaEstaba { nombre, version } => {
                assert_eq!(nombre, "traza.gpx");
                assert_eq!(version, "");
            }
            otro => panic!("idéntico no se duplica: {otro:?}"),
        }
        assert_eq!(listar(&d).len(), 1);
        let _ = fs::remove_dir_all(&d);
    }
}
