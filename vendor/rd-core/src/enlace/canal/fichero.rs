//! Fichero por el canal `file` (historia 3.2). Troceo, offsets, sha256 y
//! validaciones: la parte que **tiene** que decidir igual en los dos extremos
//! (AD-14). Aquí no hay disco, ni Qt, ni hilos: los armazones leen y escriben
//! bytes y este módulo dice qué es válido, en qué orden va y cuándo el
//! contenido es el que se anunció.
//!
//! El registro del canal tiene un tipo por cada paso (D4 de la 3.2):
//! `file_push` (18, metadatos), `file_trozo` (19, **sólo** por `file`),
//! `file_ready` (20, acuse del teléfono) y `session_start` (22, el único que
//! arranca). `panel_decision` (21) es del panel de la 3.2b.
//!
//! Reanudar es una decisión sobre metadatos, no sobre bytes: se reanuda
//! únicamente si el `.parcial` declara **el mismo nombre, tamaño y sha256**
//! (`reanudar_desde`). Un trozo fuera de orden no se recoloca: es `protocolo`.
//! Y el sha256 que no cuadra al cerrar no se negocia: el `.parcial` se tira y
//! el acuse lo dice (`Fallo::Sha256`).

use std::io::{self, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Tope de Fichero que admite el lector del dispositivo (3.1). El mismo número
/// en los dos extremos: un `file_push` que lo pase se rechaza antes de escribir
/// un byte, no cuando el lector lo descubra al final.
pub const TAM_MAX: u64 = 64 * 1024 * 1024;

/// Los tokens estables de [`RechazoFichero::motivo`], que es lo que viaja en
/// `file_ready.motivo` y lo que el armazón lee para decidir si la transferencia
/// sigue teniendo sentido (por ejemplo: un `sha256` que no cuadra no se
/// reanuda). Están escritos una vez y los dos extremos usan **la misma**
/// constante: si mañana uno se renombra, se renombra en los dos sitios o no
/// compila; el lado que decide soltar la transferencia no se queda mirando una
/// cadena que ya nadie emite.
pub mod motivo {
    /// El nombre no es un `.gpx` simple (barras, `..`, controles, largo).
    pub const NOMBRE: &str = "nombre";
    /// Tamaño fuera de rango (0 o por encima de [`super::TAM_MAX`]).
    pub const TAM: &str = "tam";
    /// El sha256 anunciado no son 64 hex minúsculos, o no cuadra al cerrar.
    pub const SHA256: &str = "sha256";
    /// La ruta local no se pudo abrir o mirar (sólo el diseñador).
    pub const RUTA: &str = "ruta";
    /// Orden de offsets, `.parcial` que no cabe, mensaje sin transferencia…
    pub const PROTOCOLO: &str = "protocolo";
}

/// Bytes de GPX por trozo. No es `TROZO_MAX` porque el trozo viaja en JSON con
/// los datos en base64: 12 000 B crudos son 16 000 B codificados, y con la
/// cabecera JSON de un nombre de [`NOMBRE_MAX`] el payload se queda por debajo
/// del tope del contrato (`TROZO_MAX`). La prueba `el_trozo_mas_grande_cabe`
/// lo fija: si alguien sube esto sin mirar, el cuadro se rechaza en la cola.
pub const TROZO_DATOS: usize = 12_000;

/// Longitud máxima del nombre (con extensión). Acotarlo no es cosmético: el
/// nombre viaja en cada trozo y es lo que mantiene el payload por debajo de
/// `TROZO_MAX`.
pub const NOMBRE_MAX: usize = 120;

/// Extensión del Fichero. El directorio puede tener otras cosas (`*.parcial`),
/// pero sólo los `.gpx` son lista.
pub const EXT: &str = ".gpx";

/// Marca de la cabecera del `.parcial`. La versión va en la marca para poder
/// cambiar el formato sin adivinar.
pub const CABECERA_PARCIAL: &str = "NAVIUS-PARCIAL 1";

/// Estados del acuse `file_ready` (D2). El teléfono manda `aceptando` con el
/// `desde` antes de los bytes, y `listo`/`rechazado` **después** del sha256:
/// son los dos acuses alrededor de la verificación, no uno por trozo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EstadoTransferencia {
    Aceptando,
    Listo,
    Rechazado,
}

/// Las tres salidas del panel (contrato §4). En la 3.2a sólo se define el
/// mensaje; el panel que lo produce es la 3.2b.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionPanel {
    Iniciar,
    Descartar,
    CerrarSinDecidir,
}

/// Lo que se anuncia de un Fichero: lo que viaja en `file_push` y lo que se
/// guarda junto al `.parcial` para decidir la reanudación.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ficha {
    pub nombre: String,
    pub tam: u64,
    pub sha256: String,
    /// Informativa (la versión de verdad se decide al cerrar, D3: el
    /// `<metadata>` puede venir detrás del `<trk>`).
    pub version_fichero: String,
}

/// Un rechazo del lado del fichero, con las dos piezas que pide la interfaz:
/// qué pasó y qué hacer. `motivo` es el token estable que viaja en
/// `file_ready.motivo` (`nombre`, `tam`, `sha256`, `version`, `protocolo`…).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RechazoFichero {
    pub motivo: String,
    pub mensaje: String,
    pub que_hacer: String,
}

impl RechazoFichero {
    pub fn nuevo(
        motivo: impl Into<String>,
        mensaje: impl Into<String>,
        que_hacer: impl Into<String>,
    ) -> Self {
        RechazoFichero {
            motivo: motivo.into(),
            mensaje: mensaje.into(),
            que_hacer: que_hacer.into(),
        }
    }
}

impl Ficha {
    /// Valida lo que puede validarse sin tocar bytes: un nombre que no se
    /// escapa del directorio, un tamaño dentro del tope y un sha256 bien
    /// formado. La versión **no** se valida aquí (D3: se decide al cerrar).
    pub fn validar(&self) -> Result<(), RechazoFichero> {
        self.validar_nombre_y_tam()?;
        if !sha256_valido(&self.sha256) {
            return Err(RechazoFichero::nuevo(
                motivo::SHA256,
                "el Fichero anuncia un sha256 que no son 64 dígitos hexadecimales",
                "vuelve a enviarlo desde el diseñador",
            ));
        }
        Ok(())
    }

    /// La mitad de [`Ficha::validar`] que no necesita el sha256, que es justo la
    /// que se puede mirar **antes** de leer un solo byte del fichero.
    pub fn validar_nombre_y_tam(&self) -> Result<(), RechazoFichero> {
        if !nombre_valido(&self.nombre) {
            return Err(RechazoFichero::nuevo(
                motivo::NOMBRE,
                format!("«{}» no es un nombre de Fichero válido", self.nombre),
                "usa un nombre de fichero .gpx sin barras ni «..»",
            ));
        }
        if self.tam == 0 {
            return Err(RechazoFichero::nuevo(
                motivo::TAM,
                "el Fichero anuncia 0 bytes",
                "un Fichero de simulación vacío no reproduce nada; revisa la exportación",
            ));
        }
        if self.tam > TAM_MAX {
            return Err(RechazoFichero::nuevo(
                motivo::TAM,
                format!(
                    "el Fichero ocupa {} bytes y el tope son {} MiB",
                    self.tam,
                    TAM_MAX / (1024 * 1024)
                ),
                "reproduce un tramo más corto: expórtalo en varios Ficheros desde el diseñador",
            ));
        }
        Ok(())
    }

    /// ¿Es el mismo Fichero? Es la regla de la reanudación: nombre, tamaño y
    /// sha256. La versión no entra (es informativa y pudo declararse distinto).
    pub fn coincide(&self, otra: &Ficha) -> bool {
        self.nombre == otra.nombre && self.tam == otra.tam && self.sha256 == otra.sha256
    }
}

/// Nombre aceptable: un nombre de fichero simple, `.gpx`, sin rutas. Rechaza
/// `..`, separadores y caracteres de control (un `\n` en el nombre rompería la
/// cabecera del `.parcial` y la línea de la lista).
pub fn nombre_valido(nombre: &str) -> bool {
    !nombre.is_empty()
        && nombre.len() <= NOMBRE_MAX
        && nombre != "."
        && nombre != ".."
        && !nombre.contains('/')
        && !nombre.contains('\\')
        && !nombre.chars().any(|c| c.is_control())
        && nombre.to_ascii_lowercase().ends_with(EXT)
}

/// sha256 en el formato del contrato: 64 dígitos hex **minúsculos**. Aceptar
/// mayúsculas sería aceptar un sha que luego no coincide con el calculado (que
/// sale en minúsculas) y rechazar el fichero al final por un detalle de forma.
pub fn sha256_valido(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn hex(digest: &[u8]) -> String {
    let mut s = String::with_capacity(64);
    for b in digest {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// sha256 de un lector, en streaming: memoria plana y el mismo camino para el
/// diseñador (antes de enviar) y el teléfono (al reanudar).
pub fn sha256_lector<R: Read>(mut r: R) -> io::Result<String> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            return Ok(hex(&h.finalize()));
        }
        h.update(&buf[..n]);
    }
}

/// sha256 de un fichero del disco. Es lo que hace idempotente reenviar el
/// mismo Fichero: si ya está con ese contenido, no se copia otra vez.
pub fn sha256_fichero(ruta: &Path) -> io::Result<String> {
    sha256_lector(std::fs::File::open(ruta)?)
}

/// Construye la ficha de un Fichero local leyéndolo una sola vez: tamaño,
/// sha256 y (si la cabecera está a la vista) la versión declarada.
///
/// El nombre y el tamaño se miran **antes** de abrir y de leer: un fichero de
/// 2 GB no se hashea para descubrir al final que no cabe. Es la misma regla que
/// la 3.1 dejó escrita para el lector («el tiempo se acota ANTES de leer»), y
/// aquí el que paga la cuenta es el hilo del diseñador, que es el que pulsó
/// «enviar».
pub fn ficha_de_ruta(ruta: &Path) -> Result<Ficha, RechazoFichero> {
    let nombre = ruta
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    // Sin abrir ni leer: `metadata` no trae el contenido y el tope se decide con
    // lo que ya se sabe (nombre y tamaño).
    let tam = std::fs::metadata(ruta)
        .map_err(|e| {
            RechazoFichero::nuevo(
                motivo::RUTA,
                format!("no se pudo mirar «{}»: {e}", ruta.display()),
                "comprueba que la ruta existe y que el diseñador puede leerla",
            )
        })?
        .len();
    Ficha {
        nombre: nombre.clone(),
        tam,
        sha256: String::new(),
        version_fichero: String::new(),
    }
    .validar_nombre_y_tam()?;

    let mut f = std::fs::File::open(ruta).map_err(|e| {
        RechazoFichero::nuevo(
            motivo::RUTA,
            format!("no se pudo abrir «{}»: {e}", ruta.display()),
            "comprueba que la ruta existe y que el diseñador puede leerla",
        )
    })?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    // Sólo se guarda el principio para olfatear `navius:sim`; el hash cubre
    // el fichero entero.
    let mut cabeza = Vec::with_capacity(64 * 1024);
    loop {
        let n = f.read(&mut buf).map_err(|e| {
            RechazoFichero::nuevo(
                motivo::RUTA,
                format!("no se pudo leer «{}»: {e}", ruta.display()),
                "vuelve a intentarlo; si persiste, exporta el Fichero otra vez",
            )
        })?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        if cabeza.len() < 64 * 1024 {
            let faltan = 64 * 1024 - cabeza.len();
            cabeza.extend_from_slice(&buf[..n.min(faltan)]);
        }
    }
    let ficha = Ficha {
        nombre,
        tam,
        sha256: hex(&h.finalize()),
        version_fichero: version_en_cabecera(&cabeza).unwrap_or_default(),
    };
    ficha.validar()?;
    Ok(ficha)
}

/// La versión de `navius:sim` si aparece en los primeros bytes. No sustituye
/// al lector (que decide la compatibilidad al cerrar la transferencia): es el
/// dato informativo del `file_push` y el atajo barato de la lista.
pub fn version_en_cabecera(bytes: &[u8]) -> Option<String> {
    let texto = String::from_utf8_lossy(bytes);
    let desde = texto.find("navius:sim")?;
    let resto = &texto[desde..];
    let ini = resto.find("version=\"")? + "version=\"".len();
    let resto = &resto[ini..];
    let fin = resto.find('"')?;
    let v = resto[..fin].trim();
    if v.is_empty() {
        None
    } else {
        Some(v.to_string())
    }
}

/// El nombre que se usará al aterrizar: el mismo si está libre y `nombre (2)`
/// (o el primero libre) si ya hay otro con ese nombre. **No se pisa** (D3), y
/// la cuenta la decide quien conoce el directorio: los nombres ocupados se
/// pasan.
///
/// `None` cuando no queda ninguno: el tope de la cuenta vive aquí y no en el
/// llamador, porque devolver el nombre original (que está ocupado) hacía que el
/// bucle de quien lo pedía no terminase nunca — y ese bucle corre en el hilo de
/// la interfaz del teléfono.
pub fn nombre_libre(nombre: &str, ocupados: &[String]) -> Option<String> {
    if !ocupados.iter().any(|o| o == nombre) {
        return Some(nombre.to_string());
    }
    let (tallo, extension) = match nombre.rsplit_once('.') {
        Some((t, e)) if !t.is_empty() => (t.to_string(), format!(".{e}")),
        _ => (nombre.to_string(), String::new()),
    };
    for n in 2..10_000u32 {
        let candidato = format!("{tallo} ({n}){extension}");
        if !ocupados.iter().any(|o| o == &candidato) {
            return Some(candidato);
        }
    }
    None
}

/// Cabecera del `.parcial`: la ficha de la transferencia. Las líneas van en
/// texto plano, sin JSON: se escribe una vez al empezar y se lee al reanudar.
pub fn cabecera_parcial(ficha: &Ficha) -> Vec<u8> {
    // La versión es informativa y viene del otro extremo: se le quitan los
    // controles (un `\n` partiría la cabecera) y se acota, para que el formato
    // de líneas siga siendo el que lee `leer_cabecera_parcial`.
    let version: String = ficha
        .version_fichero
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    format!(
        "{CABECERA_PARCIAL}\n{}\n{}\n{}\n{version}\n",
        ficha.nombre, ficha.tam, ficha.sha256
    )
    .into_bytes()
}

/// Lee la cabecera del `.parcial`. Devuelve la ficha y cuántos bytes ocupa la
/// cabecera (para saber dónde empiezan los datos). Cualquier cosa rara es
/// «no reanudable»: se empieza de cero, que es más barato que adivinar.
pub fn leer_cabecera_parcial(bytes: &[u8]) -> Result<(Ficha, usize), String> {
    let texto = std::str::from_utf8(bytes).map_err(|_| "la cabecera del parcial no es UTF-8".to_string())?;
    let mut lineas = texto.split_inclusive('\n');
    let marca = lineas.next().ok_or("parcial vacío")?;
    if marca.trim_end() != CABECERA_PARCIAL {
        return Err(format!("marca de parcial desconocida: {}", marca.trim_end()));
    }
    let nombre = lineas.next().ok_or("parcial sin nombre")?.trim_end_matches('\n').to_string();
    let tam: u64 = lineas
        .next()
        .ok_or("parcial sin tamaño")?
        .trim_end_matches('\n')
        .parse()
        .map_err(|_| "tamaño del parcial ilegible".to_string())?;
    let sha256 = lineas.next().ok_or("parcial sin sha256")?.trim_end_matches('\n').to_string();
    let version = lineas.next().ok_or("parcial sin versión")?.trim_end_matches('\n').to_string();
    let usado: usize = marca.len()
        + nombre.len()
        + 1
        + tam.to_string().len()
        + 1
        + sha256.len()
        + 1
        + version.len()
        + 1;
    let ficha = Ficha { nombre, tam, sha256, version_fichero: version };
    ficha.validar().map_err(|r| format!("{}: {}", r.motivo, r.mensaje))?;
    Ok((ficha, usado))
}

/// ¿Se puede reanudar? Devuelve el offset por el que seguir. Sólo se reanuda
/// si el `.parcial` declara **la misma** ficha y sus datos no pasan del
/// tamaño: un `.parcial` de otro contenido es basura, no una reanudación.
pub fn reanudar_desde(guardada: Option<&Ficha>, nueva: &Ficha, datos: u64) -> u64 {
    match guardada {
        Some(g) if g.coincide(nueva) && datos <= nueva.tam => datos,
        _ => 0,
    }
}

/// Resultado de aceptar un trozo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progreso {
    /// Offset del primer byte de este trozo.
    pub desde: u64,
    /// Bytes aceptados.
    pub escritos: usize,
    /// Con este trozo el contenido está completo.
    pub completo: bool,
}

/// Por qué no se aceptó un trozo. `FueraDeOrden` es `protocolo`: no se
/// recoloca ni se espera, porque un emisor que desordena no habla este
/// contrato. `Sha256` es el cierre que no cuadra y obliga a tirar el parcial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fallo {
    FueraDeOrden { esperado: u64, recibido: u64 },
    Pasado { tam: u64, recibido: u64, escritos: usize },
    Sha256 { esperado: String, obtenido: String },
}

/// Recepción de un Fichero: lleva el offset esperado y el sha256 acumulado.
/// El armazón sólo le pasa los bytes en orden y escribe lo que acepta.
#[derive(Debug)]
pub struct Recepcion {
    ficha: Ficha,
    offset: u64,
    hasher: Sha256,
}

impl Recepcion {
    pub fn nueva(ficha: Ficha) -> Self {
        Recepcion {
            ficha,
            offset: 0,
            hasher: Sha256::new(),
        }
    }

    pub fn ficha(&self) -> &Ficha {
        &self.ficha
    }

    pub fn offset(&self) -> u64 {
        self.offset
    }

    pub fn completo(&self) -> bool {
        self.offset == self.ficha.tam
    }

    /// Alimenta bytes ya presentes en el `.parcial` (reanudación). No puede
    /// pasar del tamaño anunciado y hay que llamarlo antes de `aceptar`.
    pub fn continuar(&mut self, datos: &[u8]) -> Result<(), Fallo> {
        let fin = self.offset + datos.len() as u64;
        if fin > self.ficha.tam {
            return Err(Fallo::Pasado {
                tam: self.ficha.tam,
                recibido: self.offset,
                escritos: datos.len(),
            });
        }
        self.hasher.update(datos);
        self.offset = fin;
        Ok(())
    }

    /// Acepta un trozo en orden. El sha256 se comprueba al completar; si no
    /// cuadra, el llamador tira el `.parcial` y acusa `Sha256`.
    pub fn aceptar(&mut self, desde: u64, datos: &[u8]) -> Result<Progreso, Fallo> {
        if desde != self.offset {
            return Err(Fallo::FueraDeOrden { esperado: self.offset, recibido: desde });
        }
        let fin = desde + datos.len() as u64;
        if fin > self.ficha.tam {
            return Err(Fallo::Pasado {
                tam: self.ficha.tam,
                recibido: desde,
                escritos: datos.len(),
            });
        }
        self.hasher.update(datos);
        self.offset = fin;
        let completo = self.completo();
        if completo {
            self.verificar()?;
        }
        Ok(Progreso { desde, escritos: datos.len(), completo })
    }

    /// Comprueba el sha256 acumulado contra el anunciado. Sólo tiene sentido
    /// con el contenido completo; con el fichero a medias no se afirma nada.
    pub fn verificar(&self) -> Result<(), Fallo> {
        let obtenido = hex(&self.hasher.clone().finalize());
        if obtenido == self.ficha.sha256 {
            Ok(())
        } else {
            Err(Fallo::Sha256 { esperado: self.ficha.sha256.clone(), obtenido })
        }
    }
}

/// Plan de envío: qué trozos mandar y desde dónde. El diseñador empieza en 0
/// (o en el `desde` que le diga el acuse) y va pidiendo offsets; leer del
/// disco es del armazón.
pub struct PlanEnvio {
    ficha: Ficha,
    siguiente: u64,
}

impl PlanEnvio {
    pub fn nuevo(ficha: Ficha, desde: u64) -> Self {
        PlanEnvio {
            siguiente: desde.min(ficha.tam),
            ficha,
        }
    }

    pub fn ficha(&self) -> &Ficha {
        &self.ficha
    }

    pub fn desde(&self) -> u64 {
        self.siguiente
    }

    pub fn terminado(&self) -> bool {
        self.siguiente >= self.ficha.tam
    }

    /// Siguiente trozo como `(offset, bytes)`. `None` cuando ya está todo
    /// planificado.
    pub fn siguiente(&mut self) -> Option<(u64, usize)> {
        if self.terminado() {
            return None;
        }
        let offset = self.siguiente;
        let n = ((self.ficha.tam - offset) as usize).min(TROZO_DATOS);
        self.siguiente += n as u64;
        Some((offset, n))
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use crate::enlace::canal::emision::TROZO_MAX;
    use crate::enlace::canal::mensajes::{FileTrozo, Mensaje};
    use crate::enlace::canal::quadro::{Canal, TipoCtl};

    fn ficha(nombre: &str, datos: &[u8]) -> Ficha {
        Ficha {
            nombre: nombre.into(),
            tam: datos.len() as u64,
            sha256: hex(&Sha256::digest(datos)),
            version_fichero: "1.0".into(),
        }
    }

    #[test]
    fn la_ficha_rechaza_lo_que_no_puede_aterrizar() {
        let buena = ficha("ruta.gpx", b"<gpx/>");
        assert_eq!(buena.validar(), Ok(()));
        let mut mala = buena.clone();
        mala.nombre = "../fuera.gpx".into();
        assert_eq!(mala.validar().unwrap_err().motivo, "nombre");
        mala.nombre = "sin-extension.xml".into();
        assert_eq!(mala.validar().unwrap_err().motivo, "nombre");
        let mut grande = buena.clone();
        grande.tam = TAM_MAX + 1;
        assert_eq!(grande.validar().unwrap_err().motivo, "tam");
        let mut vacia = buena.clone();
        vacia.tam = 0;
        assert_eq!(vacia.validar().unwrap_err().motivo, "tam");
        let mut sin_sha = buena.clone();
        sin_sha.sha256 = "ABC".into();
        assert_eq!(sin_sha.validar().unwrap_err().motivo, "sha256");
        let mut mayus = buena;
        mayus.sha256 = "A".repeat(64);
        assert_eq!(
            mayus.validar().unwrap_err().motivo,
            "sha256",
            "el contrato pide minúsculas y el hash calculado sale en minúsculas"
        );
    }

    /// El nombre es lo único que cruza del cable al disco: si se colara una
    /// barra o un `..`, un `file_push` escribiría fuera del directorio.
    #[test]
    fn el_nombre_no_se_escapa_del_directorio() {
        assert!(nombre_valido("traza.gpx"));
        assert!(nombre_valido("traza (2).gpx"));
        for malo in ["", ".", "..", "../x.gpx", "a/b.gpx", "a\\b.gpx", "a\nb.gpx", "x.xml"] {
            assert!(!nombre_valido(malo), "«{malo}» no debería valer");
        }
        assert!(!nombre_valido(&format!("{}.gpx", "x".repeat(NOMBRE_MAX))));
    }

    #[test]
    fn el_nombre_libre_no_pisa_y_cuenta() {
        let ocupados = vec!["ruta.gpx".to_string(), "ruta (2).gpx".to_string()];
        assert_eq!(nombre_libre("otra.gpx", &ocupados).as_deref(), Some("otra.gpx"));
        assert_eq!(nombre_libre("ruta.gpx", &ocupados).as_deref(), Some("ruta (3).gpx"));
        assert_eq!(nombre_libre("ruta.gpx", &[]).as_deref(), Some("ruta.gpx"));
        // Sin hueco no se devuelve el nombre ocupado (eso hacía girar al
        // llamador para siempre): se dice que no hay.
        let lleno: Vec<String> = (0..10_000u32)
            .map(|n| if n == 0 { "ruta.gpx".to_string() } else { format!("ruta ({n}).gpx") })
            .collect();
        assert_eq!(nombre_libre("ruta.gpx", &lleno), None);
    }

    /// La reanudación se decide por la ficha, no por el nombre del `.parcial`:
    /// mismo nombre, tamaño y sha256, o se empieza de cero.
    #[test]
    fn solo_se_reanuda_con_la_misma_ficha() {
        let datos = b"<gpx>contenido</gpx>";
        let f = ficha("ruta.gpx", datos);
        assert_eq!(reanudar_desde(Some(&f), &f, 7), 7);
        // Otro contenido con el mismo nombre no es una reanudación.
        let otra = ficha("ruta.gpx", b"otro contenido distinto");
        let mut otra2 = otra.clone();
        otra2.tam = f.tam;
        assert_eq!(reanudar_desde(Some(&otra2), &f, 7), 0);
        // Y un parcial más largo que el fichero tampoco.
        assert_eq!(reanudar_desde(Some(&f), &f, f.tam + 1), 0);
        // Sin parcial, desde el principio.
        assert_eq!(reanudar_desde(None, &f, 7), 0);
    }

    /// Dos acuses alrededor del sha256: al completar se verifica, y un sha que
    /// no cuadra es un fallo declarado (el armazón tira el `.parcial`).
    #[test]
    fn el_sha256_se_verifica_al_completar() {
        let datos = b"<gpx>0123456789</gpx>";
        let f = ficha("ruta.gpx", datos);
        let mut r = Recepcion::nueva(f.clone());
        let mitad = datos.len() / 2;
        assert!(!r.aceptar(0, &datos[..mitad]).unwrap().completo);
        let fin = r.aceptar(mitad as u64, &datos[mitad..]).unwrap();
        assert!(fin.completo);
        assert_eq!(r.offset(), f.tam);

        // El mismo contenido con un sha anunciado distinto: no se acepta el
        // cierre.
        let mut malo = ficha("ruta.gpx", datos);
        malo.sha256 = "0".repeat(64);
        let mut r = Recepcion::nueva(malo);
        let e = r.aceptar(0, datos).unwrap_err();
        assert!(matches!(e, Fallo::Sha256 { .. }), "{e:?}");
    }

    /// Trozo fuera de orden ⇒ protocolo: no se recoloca ni se salta.
    #[test]
    fn un_trozo_fuera_de_orden_es_protocolo() {
        let f = ficha("ruta.gpx", b"0123456789");
        let mut r = Recepcion::nueva(f);
        r.aceptar(0, b"0123").unwrap();
        let e = r.aceptar(6, b"6789").unwrap_err();
        assert_eq!(e, Fallo::FueraDeOrden { esperado: 4, recibido: 6 });
        // Y no ha avanzado: el siguiente trozo bueno sigue siendo el 4.
        assert_eq!(r.offset(), 4);
        assert!(matches!(r.aceptar(4, b"4567890"), Err(Fallo::Pasado { .. })));
    }

    /// Reanudar alimenta el sha con lo que ya había en disco: el hash final es
    /// el del fichero entero, no el de la mitad nueva.
    #[test]
    fn reanudar_hashea_lo_que_ya_estaba() {
        let datos = b"<gpx>0123456789</gpx>";
        let f = ficha("ruta.gpx", datos);
        let corte = 10;
        let mut r = Recepcion::nueva(f.clone());
        r.continuar(&datos[..corte]).unwrap();
        assert_eq!(r.offset(), corte as u64);
        let p = r.aceptar(corte as u64, &datos[corte..]).unwrap();
        assert!(p.completo);
        assert_eq!(r.verificar(), Ok(()));
    }

    /// El `.parcial` lleva su ficha para poder decidir sin adivinar, y una
    /// cabecera rota no se interpreta a medias.
    #[test]
    fn la_cabecera_del_parcial_va_y_vuelve() {
        let f = ficha("ruta.gpx", b"<gpx/>");
        let cab = cabecera_parcial(&f);
        let (leida, usado) = leer_cabecera_parcial(&cab).expect("cabecera válida");
        assert_eq!(leida, f);
        assert_eq!(usado, cab.len());
        assert!(leer_cabecera_parcial(b"otra cosa\n").is_err());
        // Un nombre con salto de línea no pasaría `validar`, así que no puede
        // partir la cabecera en dos.
        let mut mala = f.clone();
        mala.nombre = "a\nb.gpx".into();
        assert!(leer_cabecera_parcial(&cabecera_parcial(&mala)).is_err());
    }

    /// El mayor trozo posible, con el nombre más largo, cabe en el cuadro.
    /// Es la cuenta que relaciona `TROZO_DATOS` con `TROZO_MAX`: si se rompe,
    /// el emisor encola un cuadro que la cola rechaza a mitad de transferencia.
    ///
    /// Se mide sobre `Mensaje::FileTrozo::sobre().carga`, que es **lo que sale al
    /// cable** (JSON con los datos en base64 y el nombre dentro), no sobre un
    /// JSON montado a mano en la prueba: si el formato del mensaje engorda, la
    /// cuenta tiene que enterarse.
    #[test]
    fn el_trozo_mas_grande_cabe() {
        let nombre = format!("{}.gpx", "x".repeat(NOMBRE_MAX - EXT.len()));
        let datos = vec![0xA5u8; TROZO_DATOS];
        let sobre = Mensaje::FileTrozo(FileTrozo::nuevo(&nombre, u64::MAX, &datos)).sobre();
        assert_eq!(sobre.tipo, TipoCtl::FileTrozo);
        assert_eq!(sobre.canal, Canal::File, "el trozo sólo viaja por `file`");
        assert!(
            sobre.carga.len() <= TROZO_MAX,
            "payload de {} B contra un tope de {TROZO_MAX} B",
            sobre.carga.len()
        );
        // Y no es un tope falso: un trozo más grande de datos sí se pasa.
        let grande = Mensaje::FileTrozo(FileTrozo::nuevo(&nombre, 0, &vec![0u8; TROZO_DATOS + 1024]))
            .sobre();
        assert!(grande.carga.len() > TROZO_MAX);
    }

    /// El plan recorre el fichero entero sin saltarse ni repetir un byte, y
    /// desde un offset reanudado termina en el mismo sitio.
    #[test]
    fn el_plan_de_envio_cubre_el_fichero() {
        let tam = (TROZO_DATOS * 2 + 37) as u64;
        let f = Ficha {
            nombre: "ruta.gpx".into(),
            tam,
            sha256: "a".repeat(64),
            version_fichero: String::new(),
        };
        let mut plan = PlanEnvio::nuevo(f.clone(), 0);
        let mut vistos = 0u64;
        while let Some((offset, n)) = plan.siguiente() {
            assert_eq!(offset, vistos);
            vistos += n as u64;
        }
        assert_eq!(vistos, tam);
        assert!(plan.terminado());
        let mut reanudado = PlanEnvio::nuevo(f, 15_000);
        assert_eq!(reanudado.siguiente(), Some((15_000, (tam - 15_000) as usize)));
    }

    /// La versión de la cabecera es un atajo barato para la lista; si el
    /// `<metadata>` va detrás, no se inventa: la ficha guardada al cerrar es la
    /// que manda.
    #[test]
    fn la_version_se_lee_de_la_cabecera_si_esta() {
        let cabecera = br#"<?xml?><gpx><metadata><extensions>
            <navius:sim version="1.0" cadence_hz="1"/></extensions></metadata>"#;
        assert_eq!(version_en_cabecera(cabecera).as_deref(), Some("1.0"));
        assert_eq!(version_en_cabecera(b"<gpx><trk/></gpx>"), None);
    }

    /// `ficha_de_ruta` es lo que usa el diseñador antes de enviar: tamaño, sha
    /// y versión de un solo pase, sin cargar el fichero en memoria.
    #[test]
    fn la_ficha_de_un_fichero_local_sale_de_una_pasada() {
        let dir = std::env::temp_dir().join(format!("rd-ficha-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ruta = dir.join("traza.gpx");
        let contenido = br#"<?xml version="1.0"?><gpx xmlns:navius="x"><metadata><extensions><navius:sim version="1.0"/></extensions></metadata><trk/></gpx>"#;
        std::fs::write(&ruta, contenido).unwrap();
        let f = ficha_de_ruta(&ruta).expect("ficha");
        assert_eq!(f.nombre, "traza.gpx");
        assert_eq!(f.tam, contenido.len() as u64);
        assert_eq!(f.sha256, hex(&Sha256::digest(contenido)));
        assert_eq!(f.version_fichero, "1.0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// El tope se mira **antes** de leer: un fichero enorme se rechaza por su
    /// tamaño sin hashearlo entero (la misma regla que la 3.1 dejó escrita).
    /// Disperso, para no escribir 64 MiB en la prueba.
    #[test]
    fn un_fichero_que_no_cabe_se_rechaza_sin_leerlo() {
        let dir = std::env::temp_dir().join(format!("rd-ficha-grande-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ruta = dir.join("enorme.gpx");
        std::fs::File::create(&ruta).unwrap().set_len(TAM_MAX + 1).unwrap();
        let t = std::time::Instant::now();
        let e = ficha_de_ruta(&ruta).unwrap_err();
        let coste = t.elapsed();
        assert_eq!(e.motivo, motivo::TAM);
        assert!(e.mensaje.contains("MiB"), "{}", e.mensaje);
        assert!(coste < std::time::Duration::from_secs(1), "tardó {coste:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Y el orden se puede ver, no sólo suponer: un fichero con el tamaño
    /// pasado y **sin permiso de lectura** sale por `tam`, no por `ruta`. Si
    /// alguien volviera a abrirlo antes de mirar el tamaño, el motivo pasaría a
    /// ser `ruta`.
    #[cfg(unix)]
    #[test]
    fn el_tamano_se_mira_antes_de_abrir() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("rd-ficha-orden-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ruta = dir.join("sin-permiso.gpx");
        std::fs::File::create(&ruta).unwrap().set_len(TAM_MAX + 1).unwrap();
        std::fs::set_permissions(&ruta, std::fs::Permissions::from_mode(0o200)).unwrap();
        let e = ficha_de_ruta(&ruta).unwrap_err();
        std::fs::set_permissions(&ruta, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(e.motivo, motivo::TAM, "{}", e.mensaje);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
