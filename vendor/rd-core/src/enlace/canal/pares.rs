//! Almacén de pares del dispositivo (`~/.config/navius/debug_pairs.json`,
//! CONTRATO-CANAL §2.3): schema cerrado, escrito atómico, y tolerancia a
//! JSON roto (se renombra y se empieza vacío: el dispositivo nunca deja de
//! arrancar por un almacén corrupto).

use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Par {
    pub nombre: String,
    /// Huella canónica (sha256 de la clave pública, hex). La SPKI DER se
    /// reconstruye de la clave; aquí basta la huella para la comparación.
    pub huella: String,
    /// Clave pública en base64 (D14.2). Sin ella no se puede verificar ninguna
    /// firma, así que un par guardado por una versión anterior no autentica: se
    /// queda en vacío y obliga a emparejar de nuevo.
    #[serde(default)]
    pub clave_pub: String,
    /// Epoch s.
    pub creado: i64,
    pub ultimo_uso: i64,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct AlmacenPares {
    pub pares: Vec<Par>,
    /// Pares descartados al leer el almacén porque la `huella` no salía de la
    /// `clave_pub` guardada (ver [`AlmacenPares::descarta_incoherentes`]). No
    /// se serializa: es de esta lectura, para que la interfaz pueda avisar.
    #[serde(skip, default)]
    pub descartados: usize,
}

#[derive(Debug)]
pub enum CargaAlmacen {
    Ok(AlmacenPares),
    /// No había nada: almacén vacío legítimo.
    Ausente,
    /// Había archivo pero ilegible: ya está renombrado a
    /// `debug_pairs.json.corrupto-<ts>` y hay que empezar vacío.
    Corrupto(PathBuf),
}

impl AlmacenPares {
    pub fn cargar(ruta: &Path) -> std::io::Result<CargaAlmacen> {
        match fs::read_to_string(ruta) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Ok(CargaAlmacen::Ausente)
            }
            Err(e) => Err(e),
            Ok(texto) => match serde_json::from_str::<AlmacenPares>(&texto) {
                Ok(mut a) => {
                    a.descarta_incoherentes();
                    Ok(CargaAlmacen::Ok(a))
                }
                Err(_) => {
                    let ts = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    // `debug_pairs.json.corrupto-<ts>`: el nombre conserva el
                    // `.json`, si no el archivo renombrado deja de parecer lo
                    // que es y nadie lo abre al revisar.
                    let destino = ruta.with_file_name(format!(
                        "{}.corrupto-{ts}",
                        ruta.file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| "debug_pairs".into())
                    ));
                    fs::rename(ruta, &destino)?;
                    Ok(CargaAlmacen::Corrupto(destino))
                }
            },
        }
    }

    pub fn guardar(&self, ruta: &Path) -> std::io::Result<()> {
        if let Some(dir) = ruta.parent() {
            // 0700: el almacén dice qué diseñadores están emparejados con este
            // teléfono y su servidor de datos. No es un secreto de estado, pero
            // tampoco es información de otro usuario de la máquina.
            fs::DirBuilder::new().mode(0o700).recursive(true).create(dir)?;
        }
        let tmp = ruta.with_extension("json.tmp");
        let texto = serde_json::to_string_pretty(self)
            .map_err(std::io::Error::other)?;
        // El archivo nace ya con 0600: con `File::create` el modo se aplica
        // después de escribir, y en medio hay una ventana con el contenido
        // puesto y el umask de turno (0644 en la práctica).
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(texto.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, ruta)?;
        // Y se sincroniza el directorio: sin esto, un corte de corriente justo
        // después del `rename` puede dejar el emparejamiento perdido.
        if let Some(dir) = ruta.parent() {
            if let Ok(d) = fs::File::open(dir) {
                let _ = d.sync_all();
            }
        }
        Ok(())
    }

    /// Tira los pares cuya `huella` no es el `sha256` de su `clave_pub`.
    ///
    /// Hace falta porque las dos mitades se usan por separado: el reto busca al
    /// par **por la huella** que el otro declara y verifica la firma con la
    /// **clave guardada**. Un almacén editado a mano con (huella del teléfono
    /// verdadero, clave del atacante) convertiría al diseñador en firmante de
    /// un impostor. Se descarta también la entrada sin `clave_pub`? No: esa es
    /// legítima (pares anteriores a D14.2) y ya se marca en la interfaz.
    pub fn descarta_incoherentes(&mut self) -> usize {
        let antes = self.pares.len();
        self.pares.retain(|p| {
            if p.clave_pub.is_empty() {
                return true; // par antiguo: se trata como no autentificado
            }
            match super::clave::clave32_desde_b64(&p.clave_pub) {
                Some(k) => super::clave::huella_de_clave(&k) == p.huella,
                None => false,
            }
        });
        self.descartados = antes - self.pares.len();
        self.descartados
    }

    /// Alta (o re-alta: same huella actualiza nombre y último uso).
    pub fn dar_alta(&mut self, nombre: &str, huella: &str, clave_pub: &str, ahora: i64) {
        if let Some(p) = self.pares.iter_mut().find(|p| p.huella == huella) {
            p.nombre = nombre.to_string();
            // La clave se reescribe si vuelve a emparejarse: es lo que hace
            // posible cambiar de semilla sin duplicar el par.
            p.clave_pub = clave_pub.to_string();
            p.ultimo_uso = ahora;
            return;
        }
        self.pares.push(Par {
            nombre: nombre.to_string(),
            huella: huella.to_string(),
            clave_pub: clave_pub.to_string(),
            creado: ahora,
            ultimo_uso: ahora,
        });
    }

    pub fn conocer(&self, huella: &str) -> Option<&Par> {
        self.pares.iter().find(|p| p.huella == huella)
    }

    pub fn usar(&mut self, huella: &str, ahora: i64) {
        if let Some(p) = self.pares.iter_mut().find(|p| p.huella == huella) {
            p.ultimo_uso = ahora;
        }
    }

    /// Revoca un par; dice si existía (la UI solo puede listar pares reales,
    /// pero la función es honesta).
    pub fn revocar(&mut self, huella: &str) -> bool {
        let antes = self.pares.len();
        self.pares.retain(|p| p.huella != huella);
        self.pares.len() != antes
    }

    pub fn revocar_todos(&mut self) -> usize {
        let n = self.pares.len();
        self.pares.clear();
        n
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    fn ruta_de_prueba(nombre: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rd-pares-{}-{nombre}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir.join("debug_pairs.json")
    }

    /// Dos pares de verdad (claves ed25519 reales), porque el almacén coteja la
    /// huella contra la clave al leer: con huellas inventadas se descartarían.
    fn dos_pares() -> Vec<(String, String)> {
        use super::super::clave::ParClaves;
        [ParClaves::generar(), ParClaves::generar()]
            .iter()
            .map(|k| (k.huella(), k.clave_pub_b64()))
            .collect()
    }

    #[test]
    fn alta_uso_revocacion_e_persistencia() {
        let ruta = ruta_de_prueba("alta");
        let p = dos_pares();
        let (h1, c1) = (&p[0].0, &p[0].1);
        let (h2, c2) = (&p[1].0, &p[1].1);
        let mut a = AlmacenPares::default();
        a.dar_alta("despacho", h1, c1, 100);
        a.dar_alta("portatil", h2, c2, 110);
        a.usar(h1, 200);
        a.guardar(&ruta).unwrap();
        match AlmacenPares::cargar(&ruta).unwrap() {
            CargaAlmacen::Ok(b) => {
                assert_eq!(b.descartados, 0, "dos pares coherentes, ninguno fuera");
                assert_eq!(b.pares.len(), 2);
                assert_eq!(b.conocer(h1).unwrap().ultimo_uso, 200);
                assert_eq!(b.conocer("despacho").map(|_| ()), None::<()>); // no se busca por nombre
            }
            otro => panic!("se esperaba Ok, llego {otro:?}"),
        }
        // re-alta con la misma huella no duplica
        let mut b = AlmacenPares::default();
        b.dar_alta("otro nombre", h1, c1, 300);
        assert_eq!(b.pares.len(), 1);
        // revocaciones
        let mut c = AlmacenPares::cargar(&ruta).ok().and_then(|x| match x {
            CargaAlmacen::Ok(a) => Some(a),
            _ => None,
        }).unwrap();
        assert!(c.revocar(h2));
        assert!(!c.revocar(h2), "segunda revocacion no existe nada");
        assert_eq!(c.revocar_todos(), 1);
        fs::remove_dir_all(ruta.parent().unwrap()).ok();
    }

    /// D16: la huella y la clave se usan por separado (el reto busca por huella
    /// y verifica con la clave), así que un almacén editado con la huella de
    /// uno y la clave de otro convierte al dueño del archivo en firmante de un
    /// impostor. Al cargar se descarta esa entrada y se cuenta, para avisar.
    #[test]
    fn almacen_editado_con_clave_ajena_se_descarta() {
        let ruta = ruta_de_prueba("incoherente");
        let p = dos_pares();
        // Huella del primero, clave del segundo.
        let malo = Par {
            nombre: "manipulado".into(),
            huella: p[0].0.clone(),
            clave_pub: p[1].1.clone(),
            creado: 1,
            ultimo_uso: 1,
        };
        let bueno = Par {
            nombre: "bueno".into(),
            huella: p[0].0.clone(),
            clave_pub: p[0].1.clone(),
            creado: 1,
            ultimo_uso: 1,
        };
        let a = AlmacenPares { pares: vec![malo, bueno], descartados: 0 };
        a.guardar(&ruta).unwrap();
        match AlmacenPares::cargar(&ruta).unwrap() {
            CargaAlmacen::Ok(b) => {
                assert_eq!(b.descartados, 1, "uno no cuadra con su huella");
                assert_eq!(b.pares.len(), 1);
                assert_eq!(b.pares[0].nombre, "bueno");
            }
            otro => panic!("se esperaba Ok, llego {otro:?}"),
        }
        // Y sin clave (par anterior a D14.2) no se descarta: eso ya lo trata la
        // interfaz marcándolo, y el rol se niega a autenticarlo.
        let sin = AlmacenPares {
            pares: vec![Par {
                nombre: "anticuado".into(),
                huella: p[0].0.clone(),
                clave_pub: String::new(),
                creado: 1,
                ultimo_uso: 1,
            }],
            descartados: 0,
        };
        sin.guardar(&ruta).unwrap();
        match AlmacenPares::cargar(&ruta).unwrap() {
            CargaAlmacen::Ok(b) => assert_eq!(b.pares.len(), 1, "sin clave no es basura"),
            otro => panic!("se esperaba Ok, llego {otro:?}"),
        }
        fs::remove_dir_all(ruta.parent().unwrap()).ok();
    }

    /// El archivo se guarda 0600 desde el primer byte y la copia corrupta
    /// conserva el sufijo `.json` para que siga pareciendo lo que es.
    #[test]
    fn permisos_y_nombre_de_la_copia_corrupta() {
        use std::os::unix::fs::PermissionsExt;
        let ruta = ruta_de_prueba("permisos");
        let p = dos_pares();
        let a = AlmacenPares {
            pares: vec![Par {
                nombre: "despacho".into(),
                huella: p[0].0.clone(),
                clave_pub: p[0].1.clone(),
                creado: 1,
                ultimo_uso: 1,
            }],
            descartados: 0,
        };
        a.guardar(&ruta).unwrap();
        let modo = fs::metadata(&ruta).unwrap().permissions().mode();
        assert_eq!(modo & 0o777, 0o600, "el almacén no se comparte, 0600");
        fs::write(&ruta, "{ roto").unwrap();
        match AlmacenPares::cargar(&ruta).unwrap() {
            CargaAlmacen::Corrupto(destino) => {
                let n = destino.file_name().unwrap().to_string_lossy().to_string();
                assert!(n.starts_with("debug_pairs.json.corrupto-"), "nombre: {n}");
            }
            otro => panic!("se esperaba Corrupto, llego {otro:?}"),
        }
        fs::remove_dir_all(ruta.parent().unwrap()).ok();
    }
    #[test]
    fn json_roto_se_renombra_y_se_empieza_vacio() {
        let ruta = ruta_de_prueba("roto");
        fs::write(&ruta, "{ esto no es json").unwrap();
        match AlmacenPares::cargar(&ruta).unwrap() {
            CargaAlmacen::Corrupto(destino) => {
                assert!(destino.exists(), "la copia corrupta se conserva");
                assert!(!ruta.exists(), "el original se va del camino");
            }
            otro => panic!("se esperaba Corrupto, llego {otro:?}"),
        }
        fs::remove_dir_all(ruta.parent().unwrap()).ok();
    }

    #[test]
    fn ausente_es_almacen_vacio_legitimo() {
        let ruta = ruta_de_prueba("ausente").join("no_existe.json");
        assert!(matches!(
            AlmacenPares::cargar(&ruta).unwrap(),
            CargaAlmacen::Ausente
        ));
    }
}
