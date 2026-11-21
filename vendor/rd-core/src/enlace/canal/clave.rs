//! Claves del extremo: par Ed25519 primario en Rust (D2) con semilla de
//! `/dev/urandom`, persistida como 32 bytes crudos (el certificado X.509 lo
//! firma el shim C++ con la SPKI que sale de aquí, D3).

use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use std::io::{Read, Write};
use std::path::Path;

use base64::Engine as _;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};

/// Prefixo DER (SPKI) de una clave de 32 bytes ed25519 (RFC 8410):
/// `SPKI ::= SEQUENCE { SEQUENCE { OID 1.3.101.112 }, BIT STRING (32) }`.
/// El OID es lo que OpenSSL mira para reconocer el tipo de clave: estaba el de
/// otra familia (2.5.29.98) y `d2i_PUBKEY` devolvía NULL en el teléfono, con lo
/// que el certificado nunca se firmaba (comprobado con `openssl pkey -pubout
/// -outform DER`, vector dorado en `spki_der_coincide_con_openssl`).
const SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

#[derive(Clone)]
pub struct ParClaves {
    pub firma: SigningKey,
}

/// Llena `b` con aleatoriedad del sistema. `/dev/urandom` está garantizado en
/// Linux (host y objetivo); sin dependencia `rand` completa (D13).
pub fn azar(b: &mut [u8]) {
    fs::File::open("/dev/urandom")
        .expect("/dev/urandom ilegible")
        .read_exact(b)
        .expect("lectura corta de /dev/urandom");
}

/// PIN de 6 dígitos con muestreo por rechazo (sin sesgo módulo).
pub fn pin_seis_digitos() -> String {
    let modulo = 1_000_000u32;
    let limite = u32::MAX - (u32::MAX % modulo);
    loop {
        let mut b = [0u8; 4];
        azar(&mut b);
        let v = u32::from_be_bytes(b);
        if v < limite {
            return format!("{:06}", v % modulo);
        }
    }
}

impl ParClaves {
    pub fn generar() -> Self {
        let mut semilla = [0u8; 32];
        azar(&mut semilla);
        ParClaves {
            firma: SigningKey::from_bytes(&semilla),
        }
    }

    /// Semilla cruda de 32 bytes (el formato persistido en disco).
    pub fn semilla(&self) -> [u8; 32] {
        self.firma.to_bytes()
    }

    pub fn desde_semilla(semilla: &[u8; 32]) -> Self {
        ParClaves {
            firma: SigningKey::from_bytes(semilla),
        }
    }

    pub fn verificacion(&self) -> VerifyingKey {
        self.firma.verifying_key()
    }

    /// Clave pública de 32 bytes cruda.
    pub fn publica(&self) -> [u8; 32] {
        self.verificacion().to_bytes()
    }

    /// Firma ed25519 en base64 (D14.3: el mismo `canon_autenticacion` lo firman
    /// los dos extremos; nada de inventar dos formatos).
    pub fn firmar(&self, msg: &[u8]) -> String {
        b64(&self.firma.sign(msg).to_bytes())
    }

    /// Clave pública en base64: es lo que viaja en `pair_begin`/`pair_ok` para
    /// que el otro lado pueda verificar firmas futuras (D14.2).
    pub fn clave_pub_b64(&self) -> String {
        b64(&self.publica())
    }

    /// SPKI DER (lo que necesita OpenSSL para construir el certificado).
    pub fn spki_der(&self) -> Vec<u8> {
        let mut v = SPKI_PREFIX.to_vec();
        v.extend_from_slice(&self.publica());
        v
    }

    /// Huella canónica del par (D3): sha256 de la clave pública, hex minúsc.
    pub fn huella(&self) -> String {
        huella_de_clave(&self.publica())
    }

    /// Carga o crea la semilla en `ruta` (`0600`). Archivo corrupto ⇒ se
    /// regenera y sobreescribe (el arreglo de pares se renombra aparte: aquí
    /// no hay nada que preservar, una semilla ilegible es inútil).
    pub fn cargar_o_crear(ruta: &Path) -> std::io::Result<Self> {
        match fs::read(ruta) {
            Ok(b) if b.len() == 32 => {
                let mut s = [0u8; 32];
                s.copy_from_slice(&b);
                Ok(Self::desde_semilla(&s))
            }
            Ok(_) | Err(_) => {
                if ruta.exists() {
                    let corrupto = ruta.with_extension("corrupto");
                    let _ = fs::rename(ruta, &corrupto);
                }
                let nuevo = Self::generar();
                Self::guardar(ruta, &nuevo)?;
                Ok(nuevo)
            }
        }
    }

    pub fn guardar(ruta: &Path, par: &Self) -> std::io::Result<()> {
        if let Some(dir) = ruta.parent() {
            fs::create_dir_all(dir)?;
        }
        // Escrito atómico: temporal + rename, para que un corte de corriente
        // no deje 12 bytes de semilla a medio escribir.
        let tmp = ruta.with_extension("tmp");
        // Nace con 0600: con `File::create` el permiso se pone después de
        // escribir la semilla, y esa ventana es con umask 0644.
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&par.semilla())?;
        f.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&tmp, ruta)?;
        Ok(())
    }
}

/// Huella canónica: sha256 de los 32 bytes de clave pública, hex minúsculas.
pub fn huella_de_clave(publica: &[u8; 32]) -> String {
    let mut h = Sha256::new();
    h.update(publica);
    let dig = h.finalize();
    let mut s = String::with_capacity(64);
    for byte in dig {
        s.push_str(&format!("{byte:02x}"));
    }
    s
}

/// Bytes que se firman en el reto-firma (D4.4), sin ambigüedad: campos
/// separados por NUL y el contexto al principio. `nonce_b64` es el nonce tal
/// como viajó en `auth_challenge` (no se re-serializa: se firma lo recibido).
/// Verifica una firma ed25519 en base64 contra `pub32`. Firma malformada, clave
/// malformada o firma que no corresponde: todo `false` — quien llama solo tiene
/// que rechazar.
pub fn verificar(pub32: &[u8; 32], msg: &[u8], firma_b64: &str) -> bool {
    let Some(fb) = desde_b64(firma_b64) else {
        return false;
    };
    let Ok(fijo) = <[u8; 64]>::try_from(fb.as_slice()) else {
        return false;
    };
    match VerifyingKey::from_bytes(pub32) {
        // `verify_strict`: rechaza firmas de subgrupo y públicos canónicos no
        // únicos. En un canal de depuración no queremos la variante tolerante.
        Ok(vk) => vk
            .verify_strict(msg, &Signature::from_bytes(&fijo))
            .is_ok(),
        Err(_) => false,
    }
}

pub fn canon_autenticacion(
    huella_dispositivo: &str,
    huella_disenador: &str,
    nonce_b64: &str,
) -> Vec<u8> {
    let mut v = b"navius-auth-v1".to_vec();
    v.push(0);
    v.extend_from_slice(huella_dispositivo.as_bytes());
    v.push(0);
    v.extend_from_slice(huella_disenador.as_bytes());
    v.push(0);
    v.extend_from_slice(nonce_b64.as_bytes());
    v
}

/// Base64 estándar con relleno (el único que usan ambos extremos).
pub fn b64(d: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(d)
}

pub fn desde_b64(s: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .ok()
}

/// Huella como se enseña en pantalla para cotejarla a ojo entre los dos
/// aparatos: los 16 últimos hex (64 bits), en mayúsculas y de cuatro en cuatro.
///
/// Existe porque la comprobación fuera de banda es la única defensa contra un
/// hombre en el medio durante el emparejamiento (D16), y no se puede hacer si
/// cada pantalla pinta un trozo distinto de una huella distinta: el teléfono
/// enseñaba los 8 primeros de la del diseñador y el diseñador los 12 últimos de
/// la del teléfono. Los dos extremos llaman aquí.
pub fn huella_para_cotejo(h: &str) -> String {
    let hex: Vec<char> = h
        .trim()
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let toma = hex.len().min(16);
    let cola = &hex[hex.len() - toma..];
    let mut fuera = String::with_capacity(toma + toma / 4);
    for (i, c) in cola.iter().enumerate() {
        if i > 0 && i % 4 == 0 {
            fuera.push(' ');
        }
        fuera.push(*c);
    }
    fuera
}

/// 32 bytes crudos desde base64, con el tamaño comprobado (D14.2: un
/// `clave_pub` de otro tamaño no es una clave, es basura). Está aquí y no en el
/// rol porque también la necesita el almacén, al cotejar huella y clave.
pub fn clave32_desde_b64(s: &str) -> Option<[u8; 32]> {
    let v = desde_b64(s)?;
    if v.len() != 32 {
        return None;
    }
    let mut k = [0u8; 32];
    k.copy_from_slice(&v);
    Some(k)
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn cotejo_a_ojo_mismo_formato_en_los_dos_extremos() {
        // 16 últimos hex, en mayúsculas, agrupados de cuatro.
        assert_eq!(
            huella_para_cotejo("00112233445566778899aabbccddeeff"),
            "8899 AABB CCDD EEFF"
        );
        // Espacios, mayúsculas o minúsculas del origen no cambian el resultado.
        assert_eq!(
            huella_para_cotejo(" 00112233445566778899AABBCCDDEEFF "),
            "8899 AABB CCDD EEFF"
        );
        // Corta: se muestra entera, sin inventarse nada.
        assert_eq!(huella_para_cotejo("abc"), "ABC");
        assert_eq!(huella_para_cotejo(""), "");
    }

    #[test]
    fn huella_de_vector_conocido() {
        // Clave pública ed25519 del vector 1 de RFC 8032 (todos los extremos
        // deben calcular la misma huella: es lo que Edu coteja en la pantalla).
        let publica: [u8; 32] = [
            0xd7, 0x5a, 0x98, 0x01, 0x82, 0xb1, 0x0a, 0xb7, 0xd5, 0x4b, 0xfe, 0xd3, 0xc9, 0x64,
            0x07, 0x3a, 0x0e, 0xe1, 0x72, 0xf3, 0xda, 0xa6, 0x23, 0x25, 0xaf, 0x02, 0x1a, 0x68,
            0xf7, 0x07, 0x51, 0x1a,
        ];
        // Vector golden: sha256 de esa clave publica, comprobado con
        // `xxd -r -p | sha256sum` aparte. Si alguien cambia la preimagen de la
        // huella, las pantallas de ambos extremos dejan de coincidir: esto.
        let h = huella_de_clave(&publica);
        assert_eq!(h, "21fe31dfa154a261626bf854046fd2271b7bed4b6abe45aa58877ef47f9721b9");
    }

    #[test]
    fn firma_y_verifica_el_reto() {
        let disp = ParClaves::generar();
        let disenador = ParClaves::generar();
        let mut nonce = [0u8; 32];
        azar(&mut nonce);
        let nonce_b64 = b64(&nonce);
        let canon = canon_autenticacion(&disp.huella(), &disenador.huella(), &nonce_b64);
        use ed25519_dalek::Signer;
        let firma = disenador.firma.sign(&canon);
        use ed25519_dalek::Verifier;
        disenador
            .verificacion()
            .verify(&canon, &firma)
            .expect("la firma del disenador debe verificar con su clave");
        let otra = ParClaves::generar();
        assert!(otra.verificacion().verify(&canon, &firma).is_err());
    }

    #[test]
    fn semilla_idempotente_en_disco() {
        let dir = std::env::temp_dir().join(format!("rd-claves-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ruta = dir.join("clave.key");
        let a = ParClaves::cargar_o_crear(&ruta).unwrap();
        let b = ParClaves::cargar_o_crear(&ruta).unwrap();
        assert_eq!(a.semilla(), b.semilla(), "la segunda carga no debe regenerar");
        std::fs::write(&ruta, b"semilla-trunca").unwrap();
        let c = ParClaves::cargar_o_crear(&ruta).unwrap();
        assert_ne!(c.semilla(), a.semilla(), "corrupta => nueva");
        assert!(dir.join("clave.corrupto").exists(), "debe conservar la corrupta");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn pin_tiene_seis_digitos() {
        for _ in 0..50 {
            let p = pin_seis_digitos();
            assert_eq!(p.len(), 6, "{p}");
            assert!(p.chars().all(|c| c.is_ascii_digit()));
        }
    }

    #[test]
    fn spki_der_lleva_la_clave_al_final() {
        let k = ParClaves::generar();
        let der = k.spki_der();
        assert_eq!(der.len(), 44);
        assert_eq!(&der[12..], &k.publica()[..]);
        assert_eq!(&der[..4], &[0x30, 0x2a, 0x30, 0x05]);
    }

    /// Vector dorado sacado de OpenSSL (no de este código):
    ///   openssl genpkey -algorithm ed25519  →  semilla …8537
    ///   openssl pkey -pubout -outform DER   →  los 44 bytes de abajo
    /// Si el prefixo se sale del RFC 8410, `d2i_PUBKEY` del shim devuelve NULL y
    /// el teléfono no firma el certificado — que es justo lo que pasó el
    /// 2026-11-20 con un OID de otra familia (2.5.29.98).
    #[test]
    fn spki_der_coincide_con_openssl() {
        let semilla: [u8; 32] = [
            0xf8, 0xb5, 0xf3, 0x62, 0x52, 0xc4, 0xa8, 0x3f, 0x53, 0xf6, 0xa0, 0x22, 0x9c, 0xa1, 0x1e, 0xb3,
            0x8b, 0x94, 0xd8, 0x8e, 0x13, 0xa7, 0x5c, 0xb9, 0x87, 0x99, 0xb9, 0x80, 0xf3, 0x35, 0x85, 0x37,
        ];
        let k = ParClaves::desde_semilla(&semilla);
        let der = k.spki_der();
        assert_eq!(
            der,
            [
                [0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00]
                    .as_slice(),
                [
                    0x7b, 0x41, 0xdb, 0xb1, 0xf4, 0xc9, 0x82, 0x61, 0xa9, 0xaa, 0xa5, 0x6d, 0xbf, 0x04, 0xcc, 0xfb,
                    0x25, 0xee, 0x98, 0x09, 0x4f, 0xd0, 0x83, 0x97, 0xb5, 0xec, 0x1b, 0x48, 0xfc, 0x67, 0x0f, 0x94,
                ]
                .as_slice(),
            ]
            .concat()
        );
    }
}
