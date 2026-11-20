//! Canal TLS del diseñador — lado dispositivo (spec 2.3). Shim fino: el C++
//! solo mueve bytes y firma el certificado (AD-10, sin hilos); toda la lógica
//! (framing, PIN, reto-firma, pares, rechazos) es `rd_core::enlace::canal`,
//! idéntica al extremo del diseñador.
//!
//! Ciclo de vida (AD-19): la escucha nace con `simGpsRealActivo` y muere al
//! desactivarlo. Con la puerta apagada no hay socket ni cola: el objeto QML
//! está instanciado pero inerte.
//!
//! Los eventos de Qt llegan a Rust por una bomba con drenaje de 10 ms que só
//! existe mientras hay eventos: el drenaje nunca corre dentro de un slot de
//! Qt, y apagar en mitad de un lote es trivialmente seguro.

use cpp::cpp;
use qmetaobject::*;
use std::cell::RefCell;
use std::ffi::{c_void, CStr};
use std::os::raw::c_char;
use std::net::IpAddr;
use std::path::PathBuf;

use rd_core::enlace::canal::{
    canon_autenticacion, descuadrar, encuadrar, huella_de_clave, origen_permitido,
    Absorcion, AlmacenPares, Canal, CargaAlmacen, CodigoError, ErrorCuadro, Mensaje, Motivo,
    ParClaves, TipoCtl,
};
use rd_core::enlace::canal::clave::{azar, b64, desde_b64, pin_seis_digitos};
use rd_core::enlace::canal::mensajes::{
    AuthChallenge, AuthResponde, ErrorCtl, EstadoDispositivo, Hello, PairBegin, PairOk,
    PairRechazado, SessionEnd,
};
use rd_core::enlace::canal::rechazo;

cpp! {{
    #include <QtCore/QByteArray>
    #include <QtCore/QCryptographicHash>
    #include <QtCore/QHash>
    #include <QtCore/QList>
    #include <QtCore/QTimer>
    #include <QtNetwork/QHostAddress>
    #include <QtNetwork/QSslCertificate>
    #include <QtNetwork/QSslConfiguration>
    #include <QtNetwork/QSslKey>
    #include <QtNetwork/QSslError>
    #include <QtNetwork/QSslSocket>
    #include <QtNetwork/QTcpServer>
    #include <QtNetwork/QTcpSocket>
    #include <openssl/evp.h>
    #include <openssl/pem.h>
    #include <openssl/x509.h>
    #include <openssl/x509v3.h>
    #include <cstdint>
    #include <cstdio>
    #include <cstring>

    // ---- certificado auto-firmado con la semilla ed25519 (D2) -------------
    static EVP_PKEY* pkey_ed25519(const unsigned char *material, int len, bool publico) {
        // DER PKCS#8 v1 / SPKI de ed25519 (RFC 8410) construido a mano: son
        // 44/48 bytes fijos; nada de tocar la API de construcción de claves.
        unsigned char buf[64];
        int off = 0;
        if (publico) {
            static const unsigned char pre[] = {0x30,0x2a,0x30,0x05,0x06,0x03,0x55,0x1d,0x62,0x12,0x21,0x00};
            memcpy(buf, pre, sizeof(pre)); off = (int)sizeof(pre);
        } else {
            static const unsigned char pre[] = {0x30,0x2e,0x02,0x01,0x00,0x30,0x05,0x06,0x03,0x55,0x1d,0x62,0x04,0x22,0x04,0x20};
            memcpy(buf, pre, sizeof(pre)); off = (int)sizeof(pre);
        }
        if (off + len > (int)sizeof(buf)) return nullptr;
        memcpy(buf + off, material, (size_t)len);
        const unsigned char *p = buf;
        return publico ? d2i_PUBKEY(nullptr, &p, off + len)
                       : d2i_PrivateKey(EVP_PKEY_ED25519, nullptr, &p, off + len);
    }

    // Devuelve "CERT\n---NAVIUS---\nKEY" en un QByteArray nuevo (liberar con
    // navius_canal_bytes_free). Devuelve nullptr si OpenSSL rechaza algo.
    // (navius_canal_qba_long/datos: acceso sin moc desde Rust.)
    extern "C" QByteArray *navius_canal_certificado(const unsigned char *semilla, int semilla_len,
                                                    const unsigned char *pub, int pub_len) {
        EVP_PKEY *pk = pkey_ed25519(semilla, semilla_len, false);
        EVP_PKEY *pu = pkey_ed25519(pub, pub_len, true);
        if (!pk || !pu) { if (pk) EVP_PKEY_free(pk); if (pu) EVP_PKEY_free(pu); return nullptr; }
        X509 *x = X509_new();
        if (!x) { EVP_PKEY_free(pk); EVP_PKEY_free(pu); return nullptr; }
        X509_set_version(x, 2);
        ASN1_INTEGER_set(X509_get_serialNumber(x), 1);
        X509_gmtime_adj(X509_getm_notBefore(x), 0);
        X509_gmtime_adj(X509_getm_notAfter(x), 60L*60L*24L*3650L); // 10 años
        X509_set_pubkey(x, pu);
        X509_NAME *name = X509_get_subject_name(x);
        X509_NAME_add_entry_by_txt(name, "CN", MBSTRING_ASC,
                                   (const unsigned char*)"navius-sim-canal", -1, -1, 0);
        X509_set_issuer_name(x, name);
        X509V3_CTX ctx;
        X509V3_set_ctx_nodb(&ctx);
        X509V3_set_ctx(&ctx, x, x, nullptr, nullptr, 0);
        X509_EXTENSION *bc = X509V3_EXT_conf_nid(nullptr, &ctx, NID_basic_constraints, "critical,CA:TRUE");
        if (bc) { X509_add_ext(x, bc, -1); X509_EXTENSION_free(bc); }
        // Digest nullptr: con ed25519 el «digest» va dentro de la propia firma.
        if (X509_sign(x, pk, nullptr) <= 0) {
            X509_free(x); EVP_PKEY_free(pk); EVP_PKEY_free(pu); return nullptr;
        }
        QByteArray out;
        BIO *bio = BIO_new(BIO_s_mem());
        PEM_write_bio_X509(bio, x);
        { BUF_MEM *bm = nullptr; BIO_ctrl(bio, BIO_CTRL_INFO, 0, (char*)&bm);
          if (bm) out += QByteArray(bm->data, (int)bm->length); }
        out += "\n---NAVIUS---\n";
        BIO_reset(bio);
        PEM_write_bio_PrivateKey(bio, pk, nullptr, nullptr, 0, nullptr, nullptr);
        { BUF_MEM *bm = nullptr; BIO_ctrl(bio, BIO_CTRL_INFO, 0, (char*)&bm);
          if (bm) out += QByteArray(bm->data, (int)bm->length); }
        BIO_free(bio);
        X509_free(x); EVP_PKEY_free(pk); EVP_PKEY_free(pu);
        return new QByteArray(out);
    }

    extern "C" void navius_canal_bytes_free(QByteArray *b) { delete b; }

    extern "C" int navius_canal_qba_long(QByteArray *b) { return b ? b->size() : 0; }
    extern "C" const unsigned char *navius_canal_qba_datos(QByteArray *b) {
        return b ? (const unsigned char*)b->constData() : nullptr;
    }

    // ---- bomba de eventos --------------------------------------------------
    // kinds: 1TLS listo (extra=ip, datos=SPKI DER del par o vacío),
    //        2 desconectado (extra=ip), 3 datos (bytes crudos),
    //        4 error_tls (extra=digest sha256 hex del cert presentado).
    struct CanalEvt { qint64 id; int kind; QByteArray datos; QByteArray extra; };

    struct BombaCanal {
        QTcpServer *servidor = nullptr;
        QSslConfiguration cfg;
        QList<QSslSocket*> vivos;
        QHash<QSslSocket*, qint64> ids;
        QHash<QSslSocket*, QByteArray> ips;
        qint64 next_id = 1;
        QList<CanalEvt> cola;
        // El bombeo lo pilota el propio objeto Rust (QTimer por instancia):
        // asi el callback llega con `&mut self` del objeto vivo de QML y no
        // hace falta registro global de punteros.
        QTimer *reloj = nullptr;
        void *ctx = nullptr;
        void (*cebo)(void *) = nullptr;

        void emitir(qint64 id, int kind, const QByteArray &d, const QByteArray &x) {
            CanalEvt e; e.id = id; e.kind = kind; e.datos = d; e.extra = x;
            cola.append(e);
        }
    };

    static BombaCanal *bomba = nullptr;

    extern "C" void navius_canal_inicializar(void (*cb)(void *), void *ctx) {
        if (!bomba) { bomba = new BombaCanal(); }
        bomba->cebo = cb;
        bomba->ctx = ctx;
        if (!bomba->reloj) {
            bomba->reloj = new QTimer();
            bomba->reloj->setInterval(10);
            QObject::connect(bomba->reloj, &QTimer::timeout, []() {
                if (!bomba) return;
                if (!bomba->cebo) return;
                // Drenaje por tanda: el cebo procesa la cola completa.
                if (!bomba->cola.isEmpty()) { bomba->cebo(bomba->ctx); }
            });
        }
        if (!bomba->reloj->isActive()) bomba->reloj->start();
    }

    // Saca el primer evento encolado. Devuelve 0 si había uno; -1 cola vacía.
    extern "C" int navius_canal_siguiente(quint64 *id, int *kind,
                                          const unsigned char **datos, int *len,
                                          const char **extra) {
        if (!bomba || bomba->cola.isEmpty()) return -1;
        static thread_local CanalEvt actual;
        actual = bomba->cola.takeFirst();
        *id = (quint64)actual.id;
        *kind = actual.kind;
        *datos = (const unsigned char*)actual.datos.constData();
        *len = (int)actual.datos.size();
        *extra = actual.extra.isEmpty() ? nullptr : actual.extra.constData();
        return 0;
    }

    extern "C" void navius_canal_pump() {
        // Drenado inmediato (humo y apagado): procesa todo lo encolado.
        if (!bomba || !bomba->cebo) return;
        bomba->cebo(bomba->ctx);
    }

    extern "C" int navius_canal_escucha(const char *cert_pem, int cert_len,
                                        const char *clave_pem, int clave_len,
                                        int puerto, char *err, int err_len) {
        if (!bomba) return -1;
        if (bomba->servidor) return 0; // ya escuchando: idempotente
        QList<QSslCertificate> cs = QSslCertificate::fromData(QByteArray(cert_pem, cert_len), QSsl::Pem);
        if (cs.isEmpty()) { if (err) snprintf(err, err_len, "certificado ilegible"); return 1; }
        // Qt 5.15 no nombra ed25519 en QSsl::KeyAlgorithm: OpenSSL detecta el
        // tipo al leer el PKCS#8; Qt solo transporta la EVP_PKEY.
        QSslKey k = QSslKey(QByteArray(clave_pem, clave_len), QSsl::Opaque, QSsl::Pem, QSsl::PrivateKey);
        if (k.isNull()) { if (err) snprintf(err, err_len, "clave privada ilegible"); return 2; }
        QSslConfiguration cfg = QSslConfiguration::defaultConfiguration();
        cfg.setLocalCertificate(cs.first());
        cfg.setPrivateKey(k);
        // Sin CA: la identidad es la huella fijada (D3), no la cadena.
        cfg.setPeerVerifyMode(QSslSocket::VerifyNone);
        cfg.setProtocol(QSsl::TlsV1_2OrLater);
        bomba->cfg = cfg;
        QTcpServer *serv = new QTcpServer();
        QObject::connect(serv, &QTcpServer::newConnection, [cfg]() {
            while (bomba && bomba->servidor && bomba->servidor->hasPendingConnections()) {
                // Qt 5: QTcpServer entrega QTcpSocket; la envoltura TLS se hace
                // heredando el descriptor (idiona en el propio qt5 «QSslServer»).
                QTcpSocket *tcp = bomba->servidor->nextPendingConnection();
                QByteArray ip = tcp->peerAddress().toString().toUtf8();
                QSslSocket *s = new QSslSocket();
                if (!s->setSocketDescriptor(tcp->socketDescriptor())) {
                    if (bomba) { QByteArray e = tcp->errorString().toUtf8();
                        tcp->abort(); delete tcp; (void)e; }
                    continue;
                }
                tcp->setParent(s); // el descriptor vive con la socket TLS
                s->setSslConfiguration(cfg);
                qint64 id = bomba->next_id++;
                bomba->ids.insert(s, id);
                bomba->ips.insert(s, ip);
                bomba->vivos.append(s);
                QObject::connect(s, &QAbstractSocket::disconnected, [s, id, ip]() {
                    if (!bomba) return;
                    bomba->emitir(id, 2, QByteArray(), ip);
                    bomba->vivos.removeAll(s);
                    bomba->ids.remove(s);
                    bomba->ips.remove(s);
                    s->deleteLater();
                });
                QObject::connect(s, &QSslSocket::encrypted, [s, id, ip]() {
                    if (!bomba) return;
                    QByteArray spki;
                    QSslCertificate pc = s->peerCertificate();
                    if (!pc.isNull()) spki = pc.publicKey().toDer();
                    bomba->emitir(id, 1, spki, ip);
                });
                // Qt 5 tiene sslErrors() como método Y señal: hace falta el cast.
                QObject::connect(s, static_cast<void (QSslSocket::*)(const QList<QSslError> &)>(&QSslSocket::sslErrors), [s, id](const QList<QSslError> &) {
                    if (!bomba) return;
                    QByteArray dig = s->peerCertificate().isNull()
                        ? QByteArray()
                        : s->peerCertificate().digest(QCryptographicHash::Sha256).toHex();
                    bomba->emitir(id, 4, QByteArray(), dig);
                });
                QObject::connect(s, &QIODevice::readyRead, [s, id]() {
                    if (!bomba) return;
                    QByteArray d = s->readAll();
                    if (!d.isEmpty()) bomba->emitir(id, 3, d, QByteArray());
                });
                s->startServerEncryption();
            }
        });
        if (!serv->listen(QHostAddress::Any, (quint16)puerto)) {
            if (err) snprintf(err, err_len, "%s", serv->errorString().toUtf8().constData());
            delete serv;
            return 3;
        }
        bomba->servidor = serv;
        return 0;
    }

    extern "C" void navius_canal_dejar_de_escuchar() {
        if (!bomba || !bomba->servidor) return;
        QTcpServer *serv = bomba->servidor;
        bomba->servidor = nullptr;
        serv->close();
        serv->deleteLater();
        // Cortar ya las vivas: la revocación y el apagado «cortan la sesión
        // al instante» (AC4), no al siguiente keep-alive.
        QList<QSslSocket*> a_cortar = bomba->vivos;
        for (QSslSocket *s : a_cortar) { s->disconnect(); s->abort(); }
        bomba->vivos.clear();
        bomba->ids.clear();
        bomba->ips.clear();
    }

    extern "C" int navius_canal_enviar(quint64 id, const unsigned char *datos, int len) {
        if (!bomba) return -1;
        for (QSslSocket *s : bomba->vivos) {
            if (bomba->ids.value(s, -1) == (qint64)id) {
                qint64 n = s->write((const char*)datos, len);
                return n == len ? 0 : (int)n;
            }
        }
        return -2; // conexión ya caída: el remitente lo tolera
    }

    extern "C" void navius_canal_cerrar(quint64 id) {
        if (!bomba) return;
        for (QSslSocket *s : bomba->vivos) {
            if (bomba->ids.value(s, -1) == (qint64)id) { s->disconnectFromHost(); return; }
        }
    }
}}


extern "C" {
    fn navius_canal_inicializar(cb: unsafe extern "C" fn(*mut c_void), ctx: *mut c_void);
    fn navius_canal_pump();
    fn navius_canal_siguiente(
        id: *mut u64,
        kind: *mut i32,
        datos: *mut *const u8,
        len: *mut i32,
        extra: *mut *const c_char,
    ) -> i32;
    fn navius_canal_certificado(
        semilla: *const u8,
        semilla_len: i32,
        pub_key: *const u8,
        pub_len: i32,
    ) -> *mut c_void;
    fn navius_canal_bytes_free(b: *mut c_void);
    fn navius_canal_qba_long(b: *mut c_void) -> i32;
    fn navius_canal_qba_datos(b: *mut c_void) -> *const u8;
    fn navius_canal_escucha(
        cert_pem: *const u8,
        cert_len: i32,
        clave_pem: *const u8,
        clave_len: i32,
        puerto: i32,
        err: *mut u8,
        err_len: i32,
    ) -> i32;
    fn navius_canal_dejar_de_escuchar();
    fn navius_canal_enviar(id: u64, datos: *const u8, len: i32) -> i32;
    fn navius_canal_cerrar(id: u64);
}

// ---------------------------------------------------------------------------
// Utilidades de tiempo y formato (sin cronómetro: 40 líneas de Hinnant)
// ---------------------------------------------------------------------------

const PUERTO_CANAL: i32 = 47_654;
const VENTANA_PIN_S: i64 = 60;

fn ahora_s() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// ISO-8601 UTC con milisegundos para el registro de rechazos.
fn ahora_iso() -> String {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let s = ms / 1000;
    let (y, m, d) = civil_desde_dias(s.div_euclid(86_400));
    let seg = s.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        seg / 3600,
        (seg % 3600) / 60,
        seg % 60,
        ms % 1000
    )
}

/// days → (y, m, d), algoritmo civil de Howard Hinnant.
fn civil_desde_dias(z0: i64) -> (i64, i64, i64) {
    let z = z0 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 32 bytes de clave pública contenidos en un SPKI ed25519 (44 B, RFC 8410).
fn spki_a_clave32(spki: &[u8]) -> Option<[u8; 32]> {
    if spki.len() != 44 {
        return None;
    }
    let mut k = [0u8; 32];
    k.copy_from_slice(&spki[12..]);
    Some(k)
}

fn hex8_del_nonce(nonce_b64: &str) -> String {
    let bytes = desde_b64(nonce_b64).unwrap_or_default();
    rd_core::enlace::canal::sha256_hex(&bytes)[..8].to_string()
}

unsafe fn qbytearray_to_string(b: *mut c_void) -> String {
    let n = navius_canal_qba_long(b) as usize;
    let p = navius_canal_qba_datos(b);
    if p.is_null() || n == 0 {
        return String::new();
    }
    String::from_utf8_lossy(std::slice::from_raw_parts(p, n)).into_owned()
}

// ---------------------------------------------------------------------------
// Estado interno
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Conexion {
    ip: String,
    /// SPKI DER del certificado presentado en el handshake TLS.
    spki: Vec<u8>,
    /// Huella declarada/verificada (tras pair o auth).
    huella: Option<String>,
    buffer: Vec<u8>,
    /// Nonce del reto emitido a esta conexión, pendiente de respuesta.
    nonce: Option<String>,
    autenticada: bool,
}

#[derive(Default)]
struct Estado {
    conexiones: std::collections::HashMap<u64, Conexion>,
    /// (PIN, segundo de caducidad).
    ventana_pin: Option<(String, i64)>,
    /// Única sesión admitida: (conexión, id).
    sesion: Option<(u64, String)>,
    pares: AlmacenPares,
    ruta_pares: PathBuf,
    clave: Option<ParClaves>,
    huella_propia: String,
    nombre_dispositivo: String,
    version: String,
    secuencia: u32,
    /// Carga perezosa del almacén (el derive Default no puede leer disco).
    inicializado: bool,
}


// ---------------------------------------------------------------------------
// Objeto publicado a QML
// ---------------------------------------------------------------------------

/// Los seis puntos del AC 2.3: emparejar con PIN, reto-firma, `busy`,
/// revocación que corta, `hello` de versiones y registro de rechazos. Toda la
/// decisión es `rd_core::enlace::canal`, el mismo código que ejecuta el
/// diseñador; aquí sólo se mueven bytes y se dispara el temporizador.
#[derive(QObject, Default)]
pub struct SimCanalQObj {
    base: qt_base_class!(trait QObject),

    /// La escucha está abierta (solo con la puerta de 2.2 activa).
    pub escuchando: qt_property!(bool; NOTIFY estado_changed),
    /// Hay algún par en el almacén.
    pub emparejado: qt_property!(bool; NOTIFY estado_changed),
    estado_changed: qt_signal!(),

    // ── estado interno (no publicado) ──────────────────────────────────────
    /// Todo el estado del protocolo. Un solo hilo (AD-10): el de QML.
    estado: RefCell<Estado>,
    /// El cebo del bombeo C++ ya se armó con este objeto.
    cebo_armado: bool,

    // ── métodos para QML ───────────────────────────────────────────────────
    /// Abre la escucha (genera clave/certificado al primer uso). Devuelve ""
    /// o un error legible en español para la pantalla de Debug.
    pub activar: qt_method!(fn activar(&mut self) -> QString {
        QString::from(self.activar_impl())
    }),

    /// Cierra la escucha y corta la sesión al instante (AD-19).
    pub desactivar: qt_method!(fn desactivar(&mut self) {
        unsafe { navius_canal_dejar_de_escuchar() };
        self.escuchando = false;
        {
            let mut e = self.estado.borrow_mut();
            e.sesion = None;
            e.ventana_pin = None;
            e.conexiones.clear();
        }
        self.estado_changed();
    }),

    /// Abre la ventana de emparejamiento (60 s) y devuelve el PIN, que la UI
    /// pinta en grande. Un solo intento: fallar la cierra (D9).
    pub emparejar: qt_method!(fn emparejar(&mut self) -> QString {
        self.asegurar_inicializado();
        let pin = pin_seis_digitos();
        self.estado.borrow_mut().ventana_pin = Some((pin.clone(), ahora_s() + VENTANA_PIN_S));
        self.estado_changed();
        QString::from(pin)
    }),

    /// Drena la cola de eventos C++ en seco. Lo usan el humo automatizado y
    /// las pruebas: sin esto habría que esperar al temporizador de 10 ms.
    pub bombear: qt_method!(fn bombear(&mut self) {
        unsafe { navius_canal_pump() };
    }),

    pub cancelar_emparejamiento: qt_method!(fn cancelar_emparejamiento(&mut self) {
        self.estado.borrow_mut().ventana_pin = None;
        self.estado_changed();
    }),

    /// El `estado` tal cual viaja por `ctl`: la pantalla y el diseñador leen
    /// lo mismo, sin dobles versiones.
    pub estado_json: qt_method!(fn estado_json(&mut self) -> QString {
        self.asegurar_inicializado();
        let est = self.estado_completo();
        let (_, carga) = Mensaje::Estado(est).serializar();
        QString::from(String::from_utf8(carga).unwrap_or_else(|_| "{}".into()))
    }),

    /// `{pin, segundos}` o `{}`: solo Debug y humo (D12). El PIN no sale por
    /// el plano de datos ni por logs.
    pub pin_vigente_json: qt_method!(fn pin_vigente_json(&self) -> QString {
        let e = self.estado.borrow();
        let j = match &e.ventana_pin {
            Some((pin, caduca)) => {
                let s = (*caduca - ahora_s()).max(0);
                if s == 0 {
                    "{}".to_string()
                } else {
                    format!("{{\"pin\":\"{pin}\",\"segundos\":{s}}}")
                }
            }
            None => "{}".to_string(),
        };
        QString::from(j)
    }),

    pub pares_json: qt_method!(fn pares_json(&mut self) -> QString {
        self.asegurar_inicializado();
        let e = self.estado.borrow();
        let items: Vec<String> = e
            .pares
            .pares
            .iter()
            .map(|p| {
                format!(
                    "{{\"nombre\":\"{}\",\"huella\":\"{}\",\"creado\":{},\"ultimo_uso\":{}}}",
                    p.nombre.replace('"', "'"),
                    p.huella,
                    p.creado,
                    p.ultimo_uso
                )
            })
            .collect();
        QString::from(format!("[{}]", items.join(",")))
    }),

    /// Revoca por huella (completa o prefijo único ≥ 8 caracteres). Si ese par
    /// tenía la sesión abierta, la corta al instante con `session_end` (AC4).
    pub revocar: qt_method!(fn revocar(&mut self, huella: QString) -> bool {
        self.asegurar_inicializado();
        let objetivo = huella.to_string().trim().to_ascii_lowercase().clone();
        let completas: Vec<String> = {
            let e = self.estado.borrow();
            e.pares.pares.iter().map(|p| p.huella.clone()).collect()
        };
        let candidatos: Vec<String> = if es_hex64(&objetivo) {
            vec![objetivo.clone()]
        } else if objetivo.len() >= 8 {
            completas.iter().filter(|h| h.starts_with(&objetivo)).cloned().collect()
        } else {
            Vec::new()
        };
        if candidatos.len() != 1 {
            return false;
        }
        let h = candidatos[0].clone();
        let a_cortar: Option<(u64, String)> = {
            let mut e = self.estado.borrow_mut();
            let sesion = e.sesion.clone();
            let con_id = sesion.filter(|(cid, _)| {
                e.conexiones.get(cid).and_then(|c| c.huella.as_deref()) == Some(h.as_str())
            });
            e.pares.revocar(&h);
            let ruta = e.ruta_pares.clone();
            let _ = e.pares.guardar(&ruta);
            if let Some((cid, _)) = &con_id {
                if e.sesion.as_ref().map(|(s, _)| s) == Some(cid) {
                    e.sesion = None;
                }
            }
            con_id
        };
        if let Some((id, sid)) = a_cortar {
            self.enviar(id, &Mensaje::SessionEnd(SessionEnd { sesion_id: sid, motivo: "revocado".into() }));
            unsafe { navius_canal_cerrar(id) };
        }
        self.sincronizar_propiedades();
        self.estado_changed();
        true
    }),

    /// Revocación total: mismo trato para la sesión en curso. Devuelve cuántos
    /// pares había.
    pub revocar_todos: qt_method!(fn revocar_todos(&mut self) -> i32 {
        self.asegurar_inicializado();
        let (n, sesion) = {
            let mut e = self.estado.borrow_mut();
            let n = e.pares.revocar_todos() as i32;
            let ruta = e.ruta_pares.clone();
            let _ = e.pares.guardar(&ruta);
            (n, e.sesion.take())
        };
        if let Some((id, sid)) = sesion {
            self.enviar(id, &Mensaje::SessionEnd(SessionEnd { sesion_id: sid, motivo: "revocado".into() }));
            unsafe { navius_canal_cerrar(id) };
        }
        self.sincronizar_propiedades();
        self.estado_changed();
        n
    }),

    /// Últimos rechazos (motivos cerrados del contrato §2.5) para Debug.
    pub rechazos_json: qt_method!(fn rechazos_json(&mut self) -> QString {
        self.asegurar_inicializado();
        let (_, ruta) = Self::rutas();
        // Las líneas del log son `ts ip motivo [datos]`; se pasan como JSON de
        // objetos sin traer un serializador al móvil: los datos ya van
        // saneados (sin saltos de línea) al registrar.
        let v = rechazo::ultimas(&ruta, 8);
        let items: Vec<String> = v
            .iter()
            .map(|l| {
                let mut it = l.splitn(4, ' ');
                let ts = it.next().unwrap_or("");
                let ip = it.next().unwrap_or("");
                let motivo = it.next().unwrap_or("");
                let datos = it.next().unwrap_or("");
                format!(
                    "{{\"ts\":\"{ts}\",\"ip\":\"{ip}\",\"motivo\":\"{motivo}\",\"datos\":\"{}\"}}",
                    datos.replace('"', "'")
                )
            })
            .collect();
        QString::from(format!("[{}]", items.join(",")))
    }),
}

/// Cebo del QTimer C++: `ctx` es este objeto vivo (hilo único; el temporizador
/// se arma aquí y se desarma al cerrar la escucha o destruir el objeto QML).
unsafe extern "C" fn cebo_canal(ctx: *mut c_void) {
    let Some(obj) = (ctx as *mut SimCanalQObj).as_mut() else { return };
    obj.drenar();
}

impl Drop for SimCanalQObj {
    fn drop(&mut self) {
        // La escucha nace y muere con este objeto (AD-19): si QML lo destruye
        // con la puerta abierta, no queda un servidor huérfano escuchando.
        if self.escuchando {
            unsafe { navius_canal_dejar_de_escuchar() };
        }
    }
}

impl SimCanalQObj {
    fn rutas() -> (PathBuf, PathBuf) {
        let base = std::env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join(".config")
            })
            .join("navius");
        (base.join("debug_pairs.json"), base.join("debug_rechazos.log"))
    }

    /// Carga almacén y clave. Perezoso porque el ctor de QML no puede fallar
    /// de forma visible; los errores salen al `activar`.
    fn asegurar_inicializado(&mut self) {
        if self.estado.borrow().inicializado {
            return;
        }
        let (ruta_pares, _) = Self::rutas();
        let ruta_key = ruta_pares
            .parent()
            .map(|p| p.join("debug_tls.key"))
            .unwrap_or_else(|| PathBuf::from("/tmp/navius_tls.key"));
        let clave = ParClaves::cargar_o_crear(&ruta_key).ok();
        let pares = match AlmacenPares::cargar(&ruta_pares) {
            Ok(CargaAlmacen::Ok(a)) => a,
            Ok(CargaAlmacen::Corrupto(destino)) => {
                eprintln!("[canal] debug_pairs.json corrupto, movido a {}", destino.display());
                AlmacenPares::default()
            }
            _ => AlmacenPares::default(),
        };
        let mut e = self.estado.borrow_mut();
        e.ruta_pares = ruta_pares;
        e.pares = pares;
        e.clave = clave;
        e.huella_propia = e.clave.as_ref().map(|k| k.huella()).unwrap_or_default();
        e.nombre_dispositivo =
            std::env::var("NAVIUS_NOMBRE_DISPOSITIVO").unwrap_or_else(|_| "epo2".into());
        e.version = env!("CARGO_PKG_VERSION").to_string();
        e.inicializado = true;
    }

    fn activar_impl(&mut self) -> String {
        self.asegurar_inicializado();
        let clave = {
            let e = self.estado.borrow();
            match &e.clave {
                Some(k) => k.clone(),
                None => return "no se pudo cargar la clave del canal".to_string(),
            }
        };
        // El certificado se (re)genera siempre desde la semilla: una firma
        // ed25519 por encendido y cero riesgos de cert↔clave desparejados. El
        // PEM se guarda sólo para que un humano lo inspeccione.
        let sem = clave.semilla();
        let pubb = clave.publica();
        let paquete = unsafe {
            let qa = navius_canal_certificado(sem.as_ptr(), sem.len() as i32, pubb.as_ptr(), pubb.len() as i32);
            if qa.is_null() {
                return "OpenSSL rechazó firmar el certificado".to_string();
            }
            let s = qbytearray_to_string(qa);
            navius_canal_bytes_free(qa);
            s
        };
        let (cert_pem, clave_pem) = match paquete.split_once("\n---NAVIUS---\n") {
            Some(t) => (t.0.to_string(), t.1.to_string()),
            None => return "certificado mal formado".to_string(),
        };
        let ruta_crt = {
            let e = self.estado.borrow();
            e.ruta_pares
                .parent()
                .map(|p| p.join("debug_tls.crt"))
                .unwrap_or_else(|| PathBuf::from("/tmp/navius_tls.crt"))
        };
        if let Some(dir) = ruta_crt.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&ruta_crt, cert_pem.as_bytes());
        let ctx = self as *mut SimCanalQObj as *mut c_void;
        let mut err = [0u8; 256];
        let rc = unsafe {
            navius_canal_escucha(
                cert_pem.as_ptr(),
                cert_pem.len() as i32,
                clave_pem.as_ptr(),
                clave_pem.len() as i32,
                PUERTO_CANAL,
                err.as_mut_ptr(),
                err.len() as i32,
            )
        };
        if rc != 0 {
            let msg = unsafe { CStr::from_ptr(err.as_ptr() as *const c_char) }.to_string_lossy().into_owned();
            return format!("no se pudo abrir la escucha en {PUERTO_CANAL}: {msg}");
        }
        // Armado del bombeo DESPUÉS de escuchar: así ningún evento llega antes
        // de que exista a quién avisarle.
        unsafe { navius_canal_inicializar(cebo_canal, ctx) };
        self.cebo_armado = true;
        self.escuchando = true;
        self.sincronizar_propiedades();
        self.estado_changed();
        String::new()
    }

    /// Drena la cola de eventos de la bomba C++. Se llama desde el QTimer (10
    /// ms) y también en seco desde el humo.
    fn drenar(&mut self) {
        let mut guardias = 0usize;
        loop {
            guardias += 1;
            if guardias > 4096 {
                break; // una cola así sería un bucle patológico: cortar y ya
            }
            let (id, kind, carga, extra) = unsafe {
                let mut id = 0u64;
                let mut kind = 0i32;
                let mut datos: *const u8 = std::ptr::null();
                let mut len = 0i32;
                let mut extra: *const c_char = std::ptr::null();
                if navius_canal_siguiente(&mut id, &mut kind, &mut datos, &mut len, &mut extra) != 0 {
                    break;
                }
                let carga: &[u8] = if datos.is_null() || len <= 0 {
                    &[]
                } else {
                    std::slice::from_raw_parts(datos, len as usize)
                };
                let extra = if extra.is_null() {
                    String::new()
                } else {
                    CStr::from_ptr(extra).to_string_lossy().into_owned()
                };
                (id, kind, carga.to_vec(), extra)
            };
            self.procesar_evento(id, kind, &carga, &extra);
        }
    }

    fn sincronizar_propiedades(&mut self) {
        let hay = !self.estado.borrow().pares.pares.is_empty();
        if hay != self.emparejado {
            self.emparejado = hay;
        }
    }

    fn rechazar(&mut self, ip: &str, motivo: Motivo, datos: Option<&str>) {
        let (_, ruta) = Self::rutas();
        let _ = rechazo::registrar(&ruta, &ahora_iso(), ip, motivo, datos);
    }

    fn estado_completo(&self) -> EstadoDispositivo {
        let e = self.estado.borrow();
        let pin_s = e
            .ventana_pin
            .as_ref()
            .map(|(_, caduca)| (*caduca - ahora_s()).max(0) as u32)
            .unwrap_or(0);
        EstadoDispositivo {
            escuchando: self.escuchando,
            pin_vigente_s: pin_s,
            emparejados: e.pares.pares.len(),
            sesion_id: e.sesion.as_ref().map(|(_, s)| s.clone()),
            version_navius: e.version.clone(),
            huella_dispositivo: e.huella_propia.clone(),
        }
    }

    fn enviar(&mut self, id: u64, msg: &Mensaje) {
        let (tipo, carga) = msg.serializar();
        let sec = {
            let mut e = self.estado.borrow_mut();
            let sec = e.secuencia;
            e.secuencia = sec.wrapping_add(1);
            sec
        };
        let bytes = encuadrar(tipo, Canal::Ctl, sec, &carga);
        unsafe {
            navius_canal_enviar(id, bytes.as_ptr(), bytes.len() as i32);
        }
    }

    fn con_ip(&self, id: u64) -> String {
        self.estado
            .borrow()
            .conexiones
            .get(&id)
            .map(|c| c.ip.clone())
            .unwrap_or_default()
    }

    // ── máquina de protocolo ───────────────────────────────────────────────

    fn procesar_evento(&mut self, id: u64, kind: i32, datos: &[u8], extra: &str) {
        match kind {
            1 => self.on_tls_listo(id, datos, extra),
            2 => self.on_desconectado(id),
            3 => self.on_datos(id, datos),
            // 4: el peer presentó un certificado que no valida por cadena.
            // Era esperado (autofirmado): la identidad se decide en auth con
            // la huella fijada, así que aquí no hay que decidir nada.
            _ => {}
        }
    }

    fn on_tls_listo(&mut self, id: u64, spki: &[u8], ip: &str) {
        // Only-private (D6): aunque el puerto esté abierto, un origen que no
        // es de red local ni link-local no entra ni a saludar.
        let permitido = ip.parse::<IpAddr>().map(|d| origen_permitido(&d)).unwrap_or(false);
        if !permitido {
            self.rechazar(ip, Motivo::OrigenNoLocal, Some(&format!("con={id}")));
            unsafe { navius_canal_cerrar(id) };
            return;
        }
        self.estado.borrow_mut().conexiones.insert(
            id,
            Conexion {
                ip: ip.to_string(),
                spki: spki.to_vec(),
                ..Default::default()
            },
        );
        // El dispositivo abre con su `hello` (contrato §4): versionado antes
        // de cualquier confianza.
        let (version, nombre) = {
            let e = self.estado.borrow();
            (e.version.clone(), e.nombre_dispositivo.clone())
        };
        self.enviar(
            id,
            &Mensaje::Hello(Hello {
                canal_version: "1.0".into(),
                producto: "navius".into(),
                version,
                dispositivo_id: nombre,
                ts: ahora_s() * 1000,
            }),
        );
    }

    fn on_desconectado(&mut self, id: u64) {
        let era_sesion = {
            let mut e = self.estado.borrow_mut();
            e.conexiones.remove(&id);
            match &e.sesion {
                Some((sid, _)) if *sid == id => {
                    e.sesion = None;
                    true
                }
                _ => false,
            }
        };
        if era_sesion {
            self.sincronizar_propiedades();
            self.estado_changed();
        }
    }

    fn on_datos(&mut self, id: u64, bytes: &[u8]) {
        let mut cuadros: Vec<(TipoCtl, Vec<u8>)> = Vec::new();
        let mut al_avisar: Option<Option<Mensaje>> = None;
        {
            let mut e = self.estado.borrow_mut();
            let Some(con) = e.conexiones.get_mut(&id) else { return };
            con.buffer.extend_from_slice(bytes);
            loop {
                match descuadrar(&mut con.buffer) {
                    Absorcion::Incompleto => break,
                    Absorcion::Cuadro(c) => cuadros.push((c.tipo, c.carga)),
                    Absorcion::Error(err) => {
                        con.buffer.clear();
                        al_avisar = Some(match err {
                            // Idioma ajeno al contrato: cierre sin respuesta.
                            ErrorCuadro::Magic | ErrorCuadro::Version(_) => None,
                            ErrorCuadro::Protocolo => Some(Mensaje::Error(ErrorCtl {
                                code: CodigoError::protocolo,
                                mensaje: "cuadro fuera del contrato".into(),
                                que_hacer: "revisar la versión del canal".into(),
                                sesion_en_curso: None,
                            })),
                        });
                        break;
                    }
                }
            }
        }
        if let Some(msg) = al_avisar.flatten() {
            let ip = self.con_ip(id);
            self.rechazar(&ip, Motivo::Protocolo, None);
            self.enviar(id, &msg);
            unsafe { navius_canal_cerrar(id) };
            return;
        }
        for (tipo, carga) in cuadros {
            self.on_mensaje(id, tipo, &carga);
        }
    }

    fn on_mensaje(&mut self, id: u64, tipo: TipoCtl, carga: &[u8]) {
        let ip = self.con_ip(id);
        let msg = match Mensaje::analizar(tipo, carga) {
            Ok(m) => m,
            Err(razon) => {
                self.rechazar(&ip, Motivo::Protocolo, Some(&razon));
                self.enviar(
                    id,
                    &Mensaje::Error(ErrorCtl {
                        code: CodigoError::protocolo,
                        mensaje: razon,
                        que_hacer: "revisar la versión del canal".into(),
                        sesion_en_curso: None,
                    }),
                );
                unsafe { navius_canal_cerrar(id) };
                return;
            }
        };
        match msg {
            Mensaje::Hello(h) => {
                if h.canal_version != "1.0" {
                    self.rechazar(&ip, Motivo::VersionNoSoportada, Some(&h.canal_version));
                    self.enviar(
                        id,
                        &Mensaje::Error(ErrorCtl {
                            code: CodigoError::version_no_soportada,
                            mensaje: format!(
                                "el diseñador declara canal {} y este Navius habla 1.0",
                                h.canal_version
                            ),
                            que_hacer: "actualizar el diseñador o Navius".into(),
                            sesion_en_curso: None,
                        }),
                    );
                    unsafe { navius_canal_cerrar(id) };
                }
                // Compatible: se espera pair_begin o la respuesta al reto.
                // Nada de negociación (AC5): o 1.0, o fuera.
            }
            Mensaje::PairBegin(p) => self.on_pair_begin(id, &ip, p),
            Mensaje::AuthResponde(r) => self.on_auth_responde(id, &ip, r),
            Mensaje::EstadoReq => {
                let est = self.estado_completo();
                self.enviar(id, &Mensaje::Estado(est));
            }
            Mensaje::SessionEnd(_) => {
                let era = {
                    let mut e = self.estado.borrow_mut();
                    match &e.sesion {
                        Some((cid, _)) if *cid == id => {
                            e.sesion = None;
                            true
                        }
                        _ => false,
                    }
                };
                if era {
                    self.sincronizar_propiedades();
                    self.estado_changed();
                }
                unsafe { navius_canal_cerrar(id) };
            }
            _ => {
                self.rechazar(&ip, Motivo::Protocolo, Some(&format!("{tipo:?} fuera de estado")));
                self.enviar(
                    id,
                    &Mensaje::Error(ErrorCtl {
                        code: CodigoError::protocolo,
                        mensaje: format!("tipo {tipo:?} no esperado aquí"),
                        que_hacer: "seguir el flujo hello → pair/auth".into(),
                        sesion_en_curso: None,
                    }),
                );
                unsafe { navius_canal_cerrar(id) };
            }
        }
    }

    fn on_pair_begin(&mut self, id: u64, ip: &str, p: PairBegin) {
        // Ventana de PIN (D9): sin ventana no hay emparejamiento, y un solo
        // intento — fallar la cierra. Eso acota el espacio de 10^6 a un
        // intento por 60 s por ventana abierta por un humano.
        let veredicto = {
            let mut e = self.estado.borrow_mut();
            match e.ventana_pin.take() {
                None => Veredicto::SinVentana,
                Some((_, caduca)) if ahora_s() >= caduca => Veredicto::Caducado,
                Some((pin, _)) => {
                    if pin == p.pin.trim() {
                        Veredicto::Ok
                    } else {
                        Veredicto::Malo
                    }
                }
            }
        };
        match veredicto {
            Veredicto::SinVentana => {
                self.rechazar(ip, Motivo::PinNoVigente, Some(&p.nombre));
                self.enviar_par_rechazado(id, CodigoError::pin_no_vigente, "no hay ventana de emparejamiento abierta");
                return;
            }
            Veredicto::Caducado => {
                self.rechazar(ip, Motivo::PinCaducado, Some(&p.nombre));
                self.enviar_par_rechazado(id, CodigoError::pin_no_vigente, "el PIN caducó; pida uno nuevo");
                return;
            }
            Veredicto::Malo => {
                self.rechazar(ip, Motivo::PinMalo, Some(&p.nombre));
                self.enviar_par_rechazado(id, CodigoError::pin_malo, "el PIN no coincide; la ventana quedó cerrada");
                return;
            }
            Veredicto::Ok => {}
        }
        // Doble atadura (D3): la huella declarada tiene que ser la clave REAL
        // de esta sesión TLS. Sin esto el PIN emparejaría con otra clave.
        let spki_conexion = self.estado.borrow().conexiones.get(&id).map(|c| c.spki.clone());
        let declarada = p.huella_pub.trim().to_ascii_lowercase();
        let clave32 = spki_conexion.as_deref().and_then(spki_a_clave32);
        match clave32 {
            Some(k) if es_hex64(&declarada) && huella_de_clave(&k) == declarada => {}
            _ => {
                self.rechazar(ip, Motivo::SpkiDesconocido, Some("huella_pub no coincide con la clave TLS"));
                self.enviar_par_rechazado(id, CodigoError::not_paired, "la clave del certificado no es la declarada");
                return;
            }
        }
        let ahora = ahora_s();
        {
            let mut e = self.estado.borrow_mut();
            e.pares.dar_alta(&p.nombre, &declarada, ahora);
            let ruta = e.ruta_pares.clone();
            if let Err(err) = e.pares.guardar(&ruta) {
                eprintln!("[canal] no se pudo guardar debug_pairs.json: {err}");
            }
            if let Some(c) = e.conexiones.get_mut(&id) {
                c.huella = Some(declarada);
            }
        }
        let (huella_disp, nombre_disp) = {
            let e = self.estado.borrow();
            (e.huella_propia.clone(), e.nombre_dispositivo.clone())
        };
        self.enviar(
            id,
            &Mensaje::PairOk(PairOk {
                huella_dispositivo: huella_disp,
                nombre_dispositivo: nombre_disp,
            }),
        );
        self.sincronizar_propiedades();
        self.estado_changed();
        // Y el reto en el mismo vuelo (D4): la primera conexión emparejada se
        // autentica sin segunda ronda.
        self.emitir_reto(id);
    }

    fn enviar_par_rechazado(&mut self, id: u64, codigo: CodigoError, mensaje: &str) {
        self.enviar(
            id,
            &Mensaje::PairRechazado(PairRechazado { codigo, mensaje: mensaje.into() }),
        );
    }

    fn emitir_reto(&mut self, id: u64) {
        let mut nonce_bytes = [0u8; 32];
        azar(&mut nonce_bytes);
        let nonce = b64(&nonce_bytes);
        {
            let mut e = self.estado.borrow_mut();
            if let Some(c) = e.conexiones.get_mut(&id) {
                c.nonce = Some(nonce.clone());
            }
        }
        self.enviar(id, &Mensaje::AuthChallenge(AuthChallenge { nonce }));
    }

    fn on_auth_responde(&mut self, id: u64, ip: &str, r: AuthResponde) {
        let (nonce, huella_disp, clave32) = {
            let e = self.estado.borrow();
            let Some(c) = e.conexiones.get(&id) else { return };
            (c.nonce.clone(), e.huella_propia.clone(), spki_a_clave32(&c.spki))
        };
        let Some(nonce) = nonce else {
            self.rechazar(ip, Motivo::Protocolo, Some("auth_responde sin reto pendiente"));
            unsafe { navius_canal_cerrar(id) };
            return;
        };
        let Some(clave32) = clave32 else {
            self.rechazar(ip, Motivo::SpkiDesconocido, Some("SPKI TLS ilegible"));
            unsafe { navius_canal_cerrar(id) };
            return;
        };
        let huella = r.huella.trim().to_ascii_lowercase();
        // Doble atadura: la huella presentada está en el almacén Y es la clave
        // real de esta sesión. Un par revocado con el certificado de otro no
        // pasa, y un par conocido con otra clave tampoco.
        let verificadora = match ed25519_dalek::VerifyingKey::from_bytes(&clave32) {
            Ok(vk)
                if huella_de_clave(&clave32) == huella
                    && self.estado.borrow().pares.conocer(&huella).is_some() =>
            {
                vk
            }
            _ => {
                let conocido = self.estado.borrow().pares.conocer(&huella).is_some();
                self.rechazar(
                    ip,
                    if conocido { Motivo::SpkiDesconocido } else { Motivo::NotPaired },
                    Some(&huella),
                );
                self.enviar(
                    id,
                    &Mensaje::Error(ErrorCtl {
                        code: CodigoError::not_paired,
                        mensaje: "ese par no está en la lista del dispositivo".into(),
                        que_hacer: "empareje desde Debug".into(),
                        sesion_en_curso: None,
                    }),
                );
                unsafe { navius_canal_cerrar(id) };
                return;
            }
        };
        let Some(firma) = desde_b64(&r.firma) else {
            self.rechazar(ip, Motivo::FirmaInvalida, Some("firma no base64"));
            unsafe { navius_canal_cerrar(id) };
            return;
        };
        let Ok(firma) = ed25519_dalek::Signature::try_from(firma.as_slice()) else {
            self.rechazar(ip, Motivo::FirmaInvalida, Some("longitud de firma inválida"));
            unsafe { navius_canal_cerrar(id) };
            return;
        };
        let canon = canon_autenticacion(&huella_disp, &huella, &nonce);
        use ed25519_dalek::Verifier;
        if verificadora.verify(&canon, &firma).is_err() {
            self.rechazar(ip, Motivo::FirmaInvalida, Some(&huella));
            unsafe { navius_canal_cerrar(id) };
            return;
        }
        // Exclusividad (AC3): una sola sesión viva; al segundo se le responde
        // `busy` con el id en curso y se le cierra.
        let ocupada = {
            let e = self.estado.borrow();
            e.sesion
                .as_ref()
                .filter(|(cid, _)| *cid != id)
                .map(|(_, s)| s.clone())
        };
        if let Some(s) = ocupada {
            self.rechazar(ip, Motivo::Busy, Some(&s));
            self.enviar(
                id,
                &Mensaje::Error(ErrorCtl {
                    code: CodigoError::busy,
                    mensaje: "ya hay una sesión del diseñador en curso".into(),
                    que_hacer: "termine la sesión en curso o use esa conexión".into(),
                    sesion_en_curso: Some(s),
                }),
            );
            unsafe { navius_canal_cerrar(id) };
            return;
        }
        {
            let mut e = self.estado.borrow_mut();
            if let Some(c) = e.conexiones.get_mut(&id) {
                c.autenticada = true;
                c.huella = Some(huella.clone());
                c.nonce = None;
            }
            e.pares.usar(&huella, ahora_s());
            let ruta = e.ruta_pares.clone();
            let _ = e.pares.guardar(&ruta);
            e.sesion = Some((id, hex8_del_nonce(&nonce)));
        }
        // Prueba de sesión admitida: `estado` (el contrato no define auth_ok).
        let est = self.estado_completo();
        self.enviar(id, &Mensaje::Estado(est));
        self.sincronizar_propiedades();
        self.estado_changed();
    }
}

fn es_hex64(s: &str) -> bool {
    !s.is_empty() && s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

enum Veredicto {
    SinVentana,
    Caducado,
    Malo,
    Ok,
}
