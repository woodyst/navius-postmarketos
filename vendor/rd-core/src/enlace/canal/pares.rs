//! Almacén de pares del dispositivo (`~/.config/navius/debug_pairs.json`,
//! CONTRATO-CANAL §2.3): schema cerrado, escrito atómico, y tolerancia a
//! JSON roto (se renombra y se empieza vacío: el dispositivo nunca deja de
//! arrancar por un almacén corrupto).

use std::fs;
use std::io::Write;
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
                Ok(a) => Ok(CargaAlmacen::Ok(a)),
                Err(_) => {
                    let ts = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let destino = ruta.with_extension(format!("corrupto-{ts}"));
                    fs::rename(ruta, &destino)?;
                    Ok(CargaAlmacen::Corrupto(destino))
                }
            },
        }
    }

    pub fn guardar(&self, ruta: &Path) -> std::io::Result<()> {
        if let Some(dir) = ruta.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = ruta.with_extension("json.tmp");
        let texto = serde_json::to_string_pretty(self)
            .map_err(std::io::Error::other)?;
        let mut f = fs::File::create(&tmp)?;
        f.write_all(texto.as_bytes())?;
        f.sync_all()?;
        fs::rename(&tmp, ruta)?;
        Ok(())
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

    #[test]
    fn alta_uso_revocacion_e_persistencia() {
        let ruta = ruta_de_prueba("alta");
        let mut a = AlmacenPares::default();
        a.dar_alta("despacho", "aa", "KAA", 100);
        a.dar_alta("portatil", "bb", "KBB", 110);
        a.usar("aa", 200);
        a.guardar(&ruta).unwrap();
        match AlmacenPares::cargar(&ruta).unwrap() {
            CargaAlmacen::Ok(b) => {
                assert_eq!(b.pares.len(), 2);
                assert_eq!(b.conocer("aa").unwrap().ultimo_uso, 200);
                assert_eq!(b.conocer("despacho").map(|_| ()), None::<()>); // no se busca por nombre
            }
            otro => panic!("se esperaba Ok, llego {otro:?}"),
        }
        // re-alta con la misma huella no duplica
        let mut b = AlmacenPares::default();
        b.dar_alta("otro nombre", "aa", "KAA", 300);
        assert_eq!(b.pares.len(), 1);
        // revocaciones
        let mut c = AlmacenPares::cargar(&ruta).ok().and_then(|x| match x {
            CargaAlmacen::Ok(a) => Some(a),
            _ => None,
        }).unwrap();
        assert!(c.revocar("bb"));
        assert!(!c.revocar("bb"), "segunda revocacion no existe nada");
        assert_eq!(c.revocar_todos(), 1);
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
