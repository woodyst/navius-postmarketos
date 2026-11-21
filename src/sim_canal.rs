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
    absorber, encuadrar, huella_para_cotejo, origen_permitido,
    Absorcion, AlmacenPares, Canal, CargaAlmacen, CodigoError, CtxDispositivo, ErrorCuadro,
    Mensaje, Motivo, ParClaves, RolDispositivo, Salida, Suceso, TipoCtl, VERSION_CANAL,
    CUADROS_POR_EVENTO, MAX_BUFER,
};
use rd_core::enlace::canal::clave::pin_seis_digitos;
use rd_core::enlace::canal::mensajes::{ErrorCtl, EstadoDispositivo, Hello};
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
    #include <openssl/ec.h>
    #include <openssl/evp.h>
    #include <openssl/obj_mac.h>
    #include <openssl/pem.h>
    #include <openssl/x509.h>
    #include <openssl/x509v3.h>
    #include <arpa/inet.h>
    #include <netinet/in.h>
    #include <sys/socket.h>
    #include <unistd.h>
    #include <cstdint>
    #include <cstdio>
    #include <cstring>

    // Qué direcciones son «red local» lo decide rd-core (`origen_permitido`);
    // el shim pregunta, no copia la regla (D1/D6). Devuelve 1 para entrar.
    extern "C" int navius_canal_origen_permitido(const char *direccion);

    // Techo de conexiones simultáneas y plazo para el apretón de manos. Son
    // números a ojo, generosos: el diseñador abre una.
    static const int MAX_VIVAS = 8;
    static const int PRAZO_HANDSHAKE_MS = 5000;

    // ---- certificado auto-firmado del TLS (D14.1) ---------------------------
    // EC P-256, y no la clave ed25519 del canal: `QSslKey` de Qt 5.15 sólo
    // conoce RSA/DSA/EC — con ed25519 devolvía una clave nula y el servidor
    // tampoco arrancaba (comprobado en el host y en el teléfono). No importa:
    // la identidad del canal son las claves ed25519 de rd-core, que se
    // verifican en el protocolo (D14.3). Aquí solo hace falta confidencialidad,
    // y el contrato pide auto-firmado con TLS ≥ 1.2.
    extern "C" QByteArray *navius_canal_certificado_ec() {
        // Ruta clásica de generación EC: `EVP_EC_gen` es de OpenSSL 3.x reciente
        // y en 3.0 no está; esto funciona en todas las variantes que puede traer
        // el dispositivo.
        EVP_PKEY *pk = nullptr;
        EVP_PKEY_CTX *kctx = EVP_PKEY_CTX_new_id(EVP_PKEY_EC, nullptr);
        if (!kctx) return nullptr;
        bool ok = EVP_PKEY_keygen_init(kctx) > 0
            && EVP_PKEY_CTX_set_ec_paramgen_curve_nid(kctx, NID_X9_62_prime256v1) > 0
            && EVP_PKEY_keygen(kctx, &pk) > 0;
        EVP_PKEY_CTX_free(kctx);
        if (!ok || !pk) return nullptr;
        X509 *x = X509_new();
        if (!x) { EVP_PKEY_free(pk); return nullptr; }
        X509_set_version(x, 2);
        ASN1_INTEGER_set(X509_get_serialNumber(x), 1);
        X509_gmtime_adj(X509_getm_notBefore(x), 0);
        X509_gmtime_adj(X509_getm_notAfter(x), 60L*60L*24L*365L);
        X509_set_pubkey(x, pk);
        X509_NAME *name = X509_get_subject_name(x);
        X509_NAME_add_entry_by_txt(name, "CN", MBSTRING_ASC,
                                   (const unsigned char*)"navius-sim-canal", -1, -1, 0);
        X509_set_issuer_name(x, name);
        X509V3_CTX ctx;
        X509V3_set_ctx_nodb(&ctx);
        X509V3_set_ctx(&ctx, x, x, nullptr, nullptr, 0);
        X509_EXTENSION *bc = X509V3_EXT_conf_nid(nullptr, &ctx, NID_basic_constraints, "critical,CA:TRUE");
        if (bc) { X509_add_ext(x, bc, -1); X509_EXTENSION_free(bc); }
        if (X509_sign(x, pk, EVP_sha256()) <= 0) {
            X509_free(x); EVP_PKEY_free(pk); return nullptr;
        }
        // Los dos PEM se escriben con `fmemopen` sobre búferes nuestros, y se
        // copian a QByteArray antes de cerrar el FILE. Es el camino tonto, y a
        // propósito: con `BIO_s_mem` + `BIO_ctrl(BIO_CTRL_INFO)` el `bm->data`
        // que se le pasaba a QByteArray era un puntero de OpenSSL, reutilizable
        // tras el `BIO_reset`, y en el teléfono (musl + OpenSSL 3.5) acabó
        // siendo texto del propio PEM — el `memcpy` de Qt pedía una fuente que
        // no era memoria y el proceso reventaba en pleno arranque. Aquí la
        // memoria la prestamos nosotros, el tamaño se comprueba y si el PEM no
        // cabe en el búfer, `PEM_write_*` falla y se nota (no se pisa nada).
        char crt_pem[4096];
        char clave_pem_buf[2048];
        QByteArray cert, clave;
        bool escrito = false;
        if (FILE *f = fmemopen(crt_pem, sizeof crt_pem, "w")) {
            if (PEM_write_X509(f, x) == 1) {
                fflush(f);   // sin esto, con fmemopen puede que aún no esté en el arreglo
                long n = ftell(f);
                if (n > 0 && n <= (long)sizeof crt_pem) cert = QByteArray(crt_pem, (int)n);
            }
            fclose(f);
        }
        if (FILE *f = fmemopen(clave_pem_buf, sizeof clave_pem_buf, "w")) {
            if (PEM_write_PrivateKey(f, pk, nullptr, nullptr, 0, nullptr, nullptr) == 1) {
                fflush(f);
                long n = ftell(f);
                if (n > 0 && n <= (long)sizeof clave_pem_buf) {
                    clave = QByteArray(clave_pem_buf, (int)n);
                }
            }
            fclose(f);
        }
        escrito = !cert.isEmpty() && !clave.isEmpty();
        X509_free(x); EVP_PKEY_free(pk);
        if (!escrito) return nullptr;
        QByteArray out = cert + "\n---NAVIUS---\n" + clave;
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

    // Aceptar con `newConnection` + `nextPendingConnection()` y pasar el
    // descriptor a un QSslSocket nuevo parece inofensivo y no lo es: el
    // QTcpSocket intermedio tiene su propio QSocketNotifier sobre ese mismo
    // descriptor, y cuando el intermediario muere el descriptor se cierra. Qt se
    // queda con una conexión establecida y un fd inválido — en la bitácora del
    // teléfono: `QSocketNotifier: Invalid socket 71 and type 'Read',
    // disabling...` —, el ClientHello no llega a leerse y el cliente corta por
    // timeout; el diseñador lo ve como `UnexpectedEof` / `Connection reset` en la
    // primera escritura. `incomingConnection()` entrega el descriptor crudo y no
    // crea nunca el intermediario: es la única forma correcta de montar un
    // servidor TLS sobre QTcpServer. Reproducido y verificado sin teléfono con
    // `tests/tls_servidor_humo.cpp` (--malo / --bueno).
    struct ServidorCanal : public QTcpServer {
        QSslConfiguration cfg;
        void incomingConnection(qintptr descriptor) override {
            if (!bomba) return;
            // El origen se comprueba AQUÍ, sobre el descriptor, antes de montar
            // nada. Filtrar en `encrypted` (como estaba) deja que cualquier
            // dirección consiga un socket, su estado TLS y su hueco en la lista
            // antes de que nadie le diga que no.
            char txt[INET6_ADDRSTRLEN] = {0};
            sockaddr_storage dir;
            socklen_t len = sizeof(dir);
            if (::getpeername((int)descriptor, (sockaddr *)&dir, &len) != 0) {
                fprintf(stderr, "[canal] conexión descartada: sin dirección de origen\n");
                ::close((int)descriptor);
                return;
            }
            if (dir.ss_family == AF_INET) {
                ::inet_ntop(AF_INET, &((const sockaddr_in *)&dir)->sin_addr, txt, sizeof(txt));
            } else if (dir.ss_family == AF_INET6) {
                ::inet_ntop(AF_INET6, &((const sockaddr_in6 *)&dir)->sin6_addr, txt, sizeof(txt));
            } else {
                fprintf(stderr, "[canal] conexión descartada: familia %d\n", (int)dir.ss_family);
                ::close((int)descriptor);
                return;
            }
            if (!navius_canal_origen_permitido(txt)) {
                fprintf(stderr, "[canal] conexión descartada por origen: %s\n", txt);
                ::close((int)descriptor);
                return;
            }
            if (bomba->vivos.size() >= MAX_VIVAS) {
                // Sin tope, quien esté en la red abre sockets a su antojo: un
                // descriptor y un estado TLS por cada una, y `navius_canal_enviar`
                // recorriendo la lista en lineal en cada cuadro.
                fprintf(stderr, "[canal] conexión descartada: ya hay %d abiertas\n",
                        bomba->vivos.size());
                ::close((int)descriptor);
                return;
            }
            QSslSocket *s = new QSslSocket();
            if (!s->setSocketDescriptor(descriptor)) {
                fprintf(stderr, "[canal] conexión rechazada al tomar el descriptor\n");
                delete s;
                return;
            }
            s->setSslConfiguration(cfg);
            QByteArray ip = s->peerAddress().toString().toUtf8();
            qint64 id = bomba->next_id++;
            fprintf(stderr, "[canal] conexión %lld desde %s\n", (long long)id, ip.constData());
            // Qt 5 no tiene plazo de apretón de manos: un cliente que conecta y
            // no manda ClientHello se queda el socket para siempre. El temporizador
            // es hijo de la socket, así que muere con ella.
            QTimer *plazo = new QTimer(s);
            plazo->setSingleShot(true);
            QObject::connect(plazo, &QTimer::timeout, [s, id, ip]() {
                if (!bomba) return;
                fprintf(stderr, "[canal] sin apretón de manos: cierre de %lld\n", (long long)id);
                // Se limpia a mano y se avisa a Rust: `abort()` no garantiza el
                // `disconnected`, y dejar la socket fuera de `vivos` sin borrarla
                // de la lista es justamente el tipo de error que se está evitando.
                bomba->vivos.removeAll(s);
                bomba->ids.remove(s);
                bomba->ips.remove(s);
                bomba->emitir(id, 2, QByteArray(), ip);
                s->abort();
                s->deleteLater();
            });
            plazo->start(PRAZO_HANDSHAKE_MS);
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
            QObject::connect(s, &QSslSocket::encrypted, [s, id, ip, plazo]() {
                if (!bomba) return;
                plazo->stop();
                (void)s;
                fprintf(stderr, "[canal] TLS en marcha (%lld)\n", (long long)id);
                bomba->emitir(id, 1, QByteArray(), ip);
            });
            // Sin esto un fallo de apretón de manos era invisible: `sslErrors`
            // sólo habla del certificado del par, y aquí no verificamos cadena.
            QObject::connect(s, &QAbstractSocket::errorOccurred, [s, id](QAbstractSocket::SocketError) {
                if (!bomba) return;
                fprintf(stderr, "[canal] error en %lld: %s\n", (long long)id,
                        s->errorString().toUtf8().constData());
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
    };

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
        // `navius_canal_inicializar` suele armarse DESPUÉS (el orden está
        // elegido a propósito en Rust), así que la bomba puede nacer aquí.
        // Nacer no arma el bombeo: eso lo hace inicializar con su cebo.
        if (!bomba) bomba = new BombaCanal();
        if (bomba->servidor) return 0; // ya escuchando: idempotente
        QList<QSslCertificate> cs = QSslCertificate::fromData(QByteArray(cert_pem, cert_len), QSsl::Pem);
        if (cs.isEmpty()) { if (err) snprintf(err, err_len, "certificado ilegible"); return 1; }
        // El tipo se nombra explícito: con QSsl::Opaque Qt 5.15 no carga
        // siquiera una EC (lo probé con un par de claves válidas).
        QSslKey k = QSslKey(QByteArray(clave_pem, clave_len), QSsl::Ec, QSsl::Pem, QSsl::PrivateKey);
        if (k.isNull()) { if (err) snprintf(err, err_len, "clave privada ilegible"); return 2; }
        QSslConfiguration cfg = QSslConfiguration::defaultConfiguration();
        cfg.setLocalCertificate(cs.first());
        cfg.setPrivateKey(k);
        // Sin CA: la identidad es la huella fijada (D3), no la cadena.
        cfg.setPeerVerifyMode(QSslSocket::VerifyNone);
        cfg.setProtocol(QSsl::TlsV1_2OrLater);
        bomba->cfg = cfg;
        ServidorCanal *serv = new ServidorCanal();
        serv->cfg = cfg;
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
        // El reloj es de la escucha: si sigue corriendo con `cebo`/`ctx` de un
        // objeto QML que ya se destruyó, la siguiente tanda es una llamada a
        // través de memoria ajena.
        if (bomba->reloj) bomba->reloj->stop();
        bomba->cebo = nullptr;
        bomba->ctx = nullptr;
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
    fn navius_canal_certificado_ec() -> *mut c_void;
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

/// Preguntado desde el shim C++ antes de montar el TLS: qué direcciones son red
/// local. Vive en rd-core y se exporta aplanada (texto → 0/1) para que el
/// teléfono no tenga dos versiones de la misma regla. Falla cerrado: null, UTF-8
/// inválido o texto que no es una dirección = no entra.
#[no_mangle]
pub extern "C" fn navius_canal_origen_permitido(direccion: *const c_char) -> i32 {
    if direccion.is_null() {
        return 0;
    }
    let Ok(texto) = (unsafe { CStr::from_ptr(direccion) }).to_str() else {
        return 0;
    };
    let texto = texto.split('%').next().unwrap_or("").trim();
    match texto.parse::<IpAddr>() {
        Ok(d) if origen_permitido(&d) => 1,
        _ => 0,
    }
}

/// Escapa para JSON un texto que no controlamos (nombres de par, datos de un
/// rechazo). Hasta ahora se sustituían las comillas por comos simples, lo que
/// deja un JSON roto con cualquier barra invertida.
fn escapa_json(s: &str) -> String {
    let mut fuera = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => fuera.push_str("\\\""),
            '\\' => fuera.push_str("\\\\"),
            '\n' => fuera.push_str("\\n"),
            '\r' => fuera.push_str("\\r"),
            '\t' => fuera.push_str("\\t"),
            c if (c as u32) < 0x20 => fuera.push_str(&format!("\\u{:04x}", c as u32)),
            c => fuera.push(c),
        }
    }
    fuera
}

/// Primeros `n` caracteres, sin partir un UTF-8 por la mitad. Vale para la
/// bitácora; un `&s[..n]` con un byte multibyte en medio es un pánico dentro de
/// un `extern "C"`, o sea, el proceso fuera.
fn cortado(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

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

/// Una conexión entrante: la máquina del protocolo (rd-core, D14.5) y el
/// búfer del codec de cuadros. Nada más: quien necesite saber en qué punto está
/// la conversación se lo pregunta a `rol`.
#[derive(Default)]
struct Conexion {
    ip: String,
    rol: RolDispositivo,
    buffer: Vec<u8>,
}

#[derive(Default)]
struct Estado {
    conexiones: std::collections::HashMap<u64, Conexion>,
    /// (PIN, segundo de caducidad).
    ventana_pin: Option<(String, i64)>,
    /// Única sesión admitida: (id de sesión, huella del diseñador). La dueño es
    /// la máquina de rd-core; aquí se guarda la conexión que la sostiene para
    /// poder cortarla al revocar (AC4).
    sesion: Option<(String, String)>,
    sesion_conexion: Option<u64>,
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
    /// Drenaje de eventos en curso. `drenar` emite `estado_changed`, y Qt
    /// despacha señales en el acto: una conexión QML podría devolver una llamada
    /// MUTANTE al propio objeto, con lo que existirían dos `&mut self` vivos
    /// (UB; es el fallo que ya cazamos en SimGpsFeed, 2.1). Con la bandera, la
    /// llamada entrante vuelve sin tocar nada y el temporizador la reintenta
    /// 10 ms después.
    drenando: bool,

    // ── métodos para QML ───────────────────────────────────────────────────
    /// Abre la escucha (genera clave/certificado al primer uso). Devuelve ""
    /// o un error legible en español para la pantalla de Debug.
    pub activar: qt_method!(fn activar(&mut self) -> QString {
        if self.ocupado() {
            return QString::from("el canal está atendiendo; reintenta en un instante");
        }
        QString::from(self.activar_impl())
    }),

    /// Cierra la escucha y corta la sesión al instante (AD-19).
    pub desactivar: qt_method!(fn desactivar(&mut self) {
        if self.ocupado() {
            return;
        }
        // Primero se avisa al diseñador: apagar la puerta corta la sesión al
        // instante (AC4), no cuando el TCP se aburra.
        let con = self.estado.borrow().sesion_conexion;
        if let Some(cid) = con {
            self.cortar(cid, "desactivada");
        }
        unsafe { navius_canal_dejar_de_escuchar() };
        self.escuchando = false;
        {
            let mut e = self.estado.borrow_mut();
            e.sesion = None;
            e.sesion_conexion = None;
            e.ventana_pin = None;
            e.conexiones.clear();
        }
        self.estado_changed();
    }),

    /// Abre la ventana de emparejamiento (60 s) y devuelve el PIN, que la UI
    /// pinta en grande. Un solo intento: fallar la cierra (D9).
    pub emparejar: qt_method!(fn emparejar(&mut self) -> QString {
        if self.ocupado() {
            return QString::from("");
        }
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
    /// Huella de *este* teléfono, en el formato común de cotejo (D16). Es la
    /// mitad que faltaba: el diseñador enseñaba un trozo de la huella del
    /// teléfono y esta pantalla otro de la del diseñador, o sea que la
    /// comprobación a ojo contra un hombre en el medio no se podía hacer.
    pub huella_propia: qt_method!(fn huella_propia(&mut self) -> QString {
        self.asegurar_inicializado();
        let e = self.estado.borrow();
        QString::from(huella_para_cotejo(&e.huella_propia))
    }),

    pub estado_json: qt_method!(fn estado_json(&mut self) -> QString {
        self.asegurar_inicializado();
        let est = self.estado_completo();
        let (_, carga) = Mensaje::Estado(est).serializar();
        QString::from(String::from_utf8(carga).unwrap_or_else(|_| "{}".into()))
    }),

    /// PIN vigente como `PIN:SEGUNDOS` (p. ej. `049317:42`), vacío si no hay
    /// ventana. Formato plano a propósito: es texto de pantalla de Debug y del
    /// canal de comandos, y así no depende de un serializador en el móvil. El
    /// PIN no sale por el plano de datos ni por el log de navegación.
    pub pin_vigente_texto: qt_method!(fn pin_vigente_texto(&self) -> QString {
        let e = self.estado.borrow();
        let t = match &e.ventana_pin {
            Some((pin, caduca)) => {
                let s = (*caduca - ahora_s()).max(0);
                if s == 0 {
                    String::new()
                } else {
                    format!("{pin}:{s}")
                }
            }
            None => String::new(),
        };
        QString::from(t)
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
                    "{{\"nombre\":\"{}\",\"huella\":\"{}\",\"cotejo\":\"{}\",\"creado\":{},\"ultimo_uso\":{},\"clave\":{}}}",
                    escapa_json(&p.nombre),
                    escapa_json(&p.huella),
                    // Lo que se pinta en la lista: mismo formato que usa el
                    // diseñador con la huella del teléfono.
                    escapa_json(&huella_para_cotejo(&p.huella)),
                    p.creado,
                    p.ultimo_uso,
                    // Sin clave pública no se puede verificar el reto: un par
                    // así data de antes de D14 y no sirve para reconectar.
                    if p.clave_pub.is_empty() { "false" } else { "true" }
                )
            })
            .collect();
        QString::from(format!("[{}]", items.join(",")))
    }),

    /// Revoca por huella (completa o prefijo único ≥ 8 caracteres). Si ese par
    /// tenía la sesión abierta, la corta al instante con `session_end` (AC4).
    pub revocar: qt_method!(fn revocar(&mut self, huella: QString) -> bool {
        if self.ocupado() {
            return false;
        }
        self.asegurar_inicializado();
        let objetivo = huella.to_string().trim().to_ascii_lowercase();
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
        let conexion_a_cortar = {
            let mut e = self.estado.borrow_mut();
            e.pares.revocar(&h);
            let ruta = e.ruta_pares.clone();
            let _ = e.pares.guardar(&ruta);
            match e.sesion_conexion {
                Some(cid) => {
                    let es_este = e
                        .conexiones
                        .get(&cid)
                        .map(|c| c.rol.huella() == Some(h.as_str()))
                        .unwrap_or(false);
                    if es_este {
                        Some(cid)
                    } else {
                        None
                    }
                }
                None => None,
            }
        };
        match conexion_a_cortar {
            // `cortar` emite el `session_end`, libera la sesión global y repinta.
            Some(cid) => {
                self.cortar(cid, "revocado");
            }
            None => {
                self.sincronizar_propiedades();
                self.estado_changed();
            }
        }
        true
    }),

    /// Revocación total: mismo trato para la sesión en curso. Devuelve cuántos
    /// pares había.
    pub revocar_todos: qt_method!(fn revocar_todos(&mut self) -> i32 {
        if self.ocupado() {
            return 0;
        }
        self.asegurar_inicializado();
        let (n, conexion) = {
            let mut e = self.estado.borrow_mut();
            let n = e.pares.revocar_todos() as i32;
            let ruta = e.ruta_pares.clone();
            let _ = e.pares.guardar(&ruta);
            (n, e.sesion_conexion)
        };
        match conexion {
            Some(cid) => {
                self.cortar(cid, "revocado");
            }
            None => {
                self.sincronizar_propiedades();
                self.estado_changed();
            }
        }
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
                    "{{\"ts\":\"{}\",\"ip\":\"{}\",\"motivo\":\"{}\",\"datos\":\"{}\"}}",
                    escapa_json(ts),
                    escapa_json(ip),
                    escapa_json(motivo),
                    escapa_json(datos)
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
            Ok(CargaAlmacen::Ok(a)) => {
                if a.descartados > 0 {
                    eprintln!(
                        "[canal] {} par(es) de debug_pairs.json no cuadran con su huella y se descartaron",
                        a.descartados
                    );
                }
                a
            }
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
        // Hitos a la bitácora: el canal arranca con la puerta del diseñador, en
        // un teléfono donde no hay depurador. Si el proceso revienta, la última
        // línea dice hasta dónde llegó (y ahorra un ciclo de empaquetado).
        self.asegurar_inicializado();
        eprintln!("[canal] 1/5 clave propia lista");
        if self.estado.borrow().clave.is_none() {
            return "no se pudo cargar la clave del canal".to_string();
        }
        // Certificado TLS auto-firmado EC P-256 (D14.1), efímero: se genera en
        // cada arranque y no identifica a nadie — la identidad son las claves
        // ed25519 que verifica rd-core. Se guarda el PEM solo para que un
        // humano lo inspecte con `openssl x509 -in debug_tls.crt -text`.
        let paquete = unsafe {
            let qa = navius_canal_certificado_ec();
            if qa.is_null() {
                return "OpenSSL rechazó firmar el certificado".to_string();
            }
            let t = qbytearray_to_string(qa);
            navius_canal_bytes_free(qa);
            t
        };
        eprintln!("[canal] 2/5 certificado EC firmado ({} bytes)", paquete.len());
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
        eprintln!("[canal] 3/5 abriendo la escucha en {PUERTO_CANAL}");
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
        eprintln!("[canal] 4/5 escucha abierta (rc={rc})");
        // Armado del bombeo DESPUÉS de escuchar: así ningún evento llega antes
        // de que exista a quién avisarle.
        unsafe { navius_canal_inicializar(cebo_canal, ctx) };
        self.cebo_armado = true;
        self.escuchando = true;
        eprintln!("[canal] 5/5 bombeo armado");
        self.sincronizar_propiedades();
        self.estado_changed();
        String::new()
    }

    /// Drena la cola de eventos de la bomba C++. Se llama desde el QTimer (10
    /// ms) y también en seco desde el humo.
    fn drenar(&mut self) {
        if self.drenando {
            return; // llamada reentrante: ver el campo `drenando`
        }
        self.drenando = true;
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
        self.drenando = false;
    }

    /// Hay un drenaje en curso: los métodos que MUTAN salen sin tocar nada.
    fn ocupado(&self) -> bool {
        self.drenando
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
            sesion_id: e.sesion.as_ref().map(|(id, _)| id.clone()),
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

    fn on_tls_listo(&mut self, id: u64, _sin_usar: &[u8], ip: &str) {
        // Only-private (D6): aunque el puerto esté abierto, un origen que no
        // es de red local ni link-local no entra ni a saludar.
        // Qt puede traer la interfaz en el texto (`fe80::1%wlan0`), y eso no
        // parsea como dirección: la zona se quita antes de decidir. Si aun así
        // no es una dirección, fuera — no se deja pasar por no saber qué era.
        let direccion = ip.split('%').next().unwrap_or("").trim();
        let permitido = direccion
            .parse::<IpAddr>()
            .map(|d| origen_permitido(&d))
            .unwrap_or(false);
        if !permitido {
            self.rechazar(ip, Motivo::OrigenNoLocal, Some(&format!("con={id}")));
            unsafe { navius_canal_cerrar(id) };
            return;
        }
        self.estado.borrow_mut().conexiones.insert(
            id,
            Conexion {
                ip: ip.to_string(),
                rol: RolDispositivo::nuevo(),
                buffer: Vec::new(),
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
                canal_version: VERSION_CANAL.into(),
                producto: "navius".into(),
                version,
                dispositivo_id: nombre,
                ts: ahora_s() * 1000,
                // El dispositivo no declara huella propia aquí: la lleva el
                // reto, firmada (D14.3). Este campo es del diseñador.
                huella_disenador: String::new(),
            }),
        );
    }

    fn on_desconectado(&mut self, id: u64) {
        let era_sesion = {
            let mut e = self.estado.borrow_mut();
            e.conexiones.remove(&id);
            if e.sesion_conexion == Some(id) {
                e.sesion = None;
                e.sesion_conexion = None;
                true
            } else {
                false
            }
        };
        // Cuesta un `eprintln!` y responde a la pregunta que el humo no
        // contestaba: si la sesión global se fue porque se fue la conexión que
        // la sostenía (20/11: `busy` y el corte por revocación fallaban porque
        // la sesión ya no estaba, y nadie decía cuándo se había ido).
        eprintln!("[canal] desconexión con {id} (libera la sesión global: {era_sesion})");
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
            // Cuadros incompletos a propósito son memoria creciente en el hilo de
            // la interfaz: un cuadro entero cabe en 64 KiB, así que 1 MiB sin
            // completar no es un descuido, es un ataque.
            if con.buffer.len() > MAX_BUFER {
                con.buffer.clear();
                al_avisar = Some(None);
            } else {
                for a in absorber(&mut con.buffer, CUADROS_POR_EVENTO) {
                    match a {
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
                        Absorcion::Incompleto => break,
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
            eprintln!("[canal] con {id} ← {tipo:?} ({} bytes)", carga.len());
            self.on_mensaje(id, tipo, &carga);
        }
    }

    /// Traduce un cuadro recibido a `Mensaje` y se lo pasa a la máquina de
    /// rd-core. Aquí no hay ninguna decisión de protocolo: sólo analizar,
    /// llamar y aplicar lo que salió.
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
        self.tratar(id, msg);
    }

    /// Llama a la máquina de esta conexión. La conexión se sale del mapa
    /// mientras corre: el contexto que necesita (pares, sesión, ventana de
    /// PIN) vive en el mismo `Estado`, y dejarla dentro obligaría a prestar dos
    /// veces el mismo `RefCell`.
    fn tratar(&mut self, id: u64, msg: Mensaje) {
        let Some(clave) = self.estado.borrow().clave.clone() else {
            // Sin clave propia no hay nada que verificar: mejor cerrar que
            // fingir una sesión sin identidad.
            unsafe { navius_canal_cerrar(id) };
            return;
        };
        let mut con = match self.estado.borrow_mut().conexiones.remove(&id) {
            Some(c) => c,
            None => return,
        };
        let ip = con.ip.clone();
        // Qué cuadro entra y en qué estado está la sesión global: con esto la
        // bitácora cuenta la historia sola (ver `on_desconectado`).
        eprintln!(
            "[canal] con {id} · sesión global {:?} · conexiones {}",
            self.estado.borrow().sesion.as_ref().map(|(i, h)| {
                format!("{}·{}", cortado(i, 8), cortado(h, 12))
            }),
            self.estado.borrow().conexiones.len(),
        );
        let sal = {
            let e = &mut *self.estado.borrow_mut();
            let mut ctx = CtxDispositivo {
                claves: &clave,
                pares: &mut e.pares,
                nombre: &e.nombre_dispositivo,
                version_navius: &e.version,
                ahora: ahora_s(),
                ventana_pin: &mut e.ventana_pin,
                sesion: &mut e.sesion,
            };
            let sal = con.rol.tratar(msg, &mut ctx);
            // Si ESTE rol es el que se quedó con la sesión global, se apunta,
            // porque es la conexión que hay que cortar al revocar (AC4).
            if con.rol.sesion().is_some() {
                e.sesion_conexion = Some(id);
            }
            // (el préstamo de `e` termina aquí: `ctx` ya no se usa)
            e.conexiones.insert(id, con);
            sal
        };
        self.aplicar(id, &ip, sal);
    }

    /// Ejecuta lo que decidió la máquina: emitir, anotar rechazos, persistir el
    /// almacén, cortar y avisar a la interfaz. Nada de esto decide el protocolo.
    fn aplicar(&mut self, id: u64, ip: &str, sal: Salida) {
        let mut pinte = false;
        for m in &sal.mensajes {
            self.enviar(id, m);
        }
        for s in sal.sucesos {
            match s {
                Suceso::ParEmparejado { huella, nombre } => {
                    self.guardar_pares();
                    println!("[canal] emparejado {nombre} ({huella})");
                    pinte = true;
                }
                Suceso::SesionAbierta { sesion_id, huella } => {
                    // `ultimo_uso` cambió en el almacén: se persiste.
                    self.guardar_pares();
                    println!("[canal] sesión {sesion_id} abierta con {huella}");
                    pinte = true;
                }
                Suceso::SesionCerrada { motivo } => {
                    let mut e = self.estado.borrow_mut();
                    if e.sesion_conexion == Some(id) || e.sesion_conexion.is_none() {
                        e.sesion = None;
                        e.sesion_conexion = None;
                    }
                    println!("[canal] sesión cerrada: {motivo}");
                    pinte = true;
                }
                Suceso::Reconectado { huella, nombre } => {
                    println!("[canal] {nombre} reconectado por reto-firma ({huella})");
                }
                Suceso::Rechazo { motivo, detalle } => {
                    self.rechazar(ip, motivo, Some(&detalle));
                }
                Suceso::Aviso { texto } => println!("[canal] {texto}"),
            }
        }
        if sal.cerrar {
            eprintln!("[canal] con {id}: la máquina manda cerrar");
            unsafe { navius_canal_cerrar(id) };
        }
        if pinte {
            self.sincronizar_propiedades();
            self.estado_changed();
        }
    }

    fn guardar_pares(&self) {
        let e = self.estado.borrow();
        let ruta = e.ruta_pares.clone();
        if let Err(err) = e.pares.guardar(&ruta) {
            eprintln!("[canal] no se pudo guardar debug_pairs.json: {err}");
        }
    }

    /// Corta la sesión de una conexión con `session_end` (revocar, apagar la
    /// puerta): la máquina decide el cuadro y libera la sesión global.
    fn cortar(&mut self, id: u64, motivo: &str) -> bool {
        let Some(clave) = self.estado.borrow().clave.clone() else {
            return false;
        };
        let mut con = match self.estado.borrow_mut().conexiones.remove(&id) {
            Some(c) => c,
            None => return false,
        };
        let ip = con.ip.clone();
        let sal = {
            let e = &mut *self.estado.borrow_mut();
            let mut ctx = CtxDispositivo {
                claves: &clave,
                pares: &mut e.pares,
                nombre: &e.nombre_dispositivo,
                version_navius: &e.version,
                ahora: ahora_s(),
                ventana_pin: &mut e.ventana_pin,
                sesion: &mut e.sesion,
            };
            let sal = con.rol.cortar(&mut ctx, motivo);
            // (el préstamo de `e` termina aquí: `ctx` ya no se usa)
            e.conexiones.insert(id, con);
            sal
        };
        let hizo = !sal.mensajes.is_empty() || !sal.sucesos.is_empty();
        self.aplicar(id, &ip, sal);
        hizo
    }
}

/// Hex de 64 dígitos minúsculos (las huellas completas; la UI de Debug acepta
/// prefijos a partir de 8 para no obligar a transcribir 64 caracteres).
fn es_hex64(s: &str) -> bool {
    !s.is_empty() && s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

#[cfg(test)]
mod pruebas {
    use super::escapa_json;

    /// El JSON de la pantalla de Debug se monta a mano, así que el escapado
    /// tiene que ser de verdad. Costó encontrarlo: con la comilla mal escapada
    /// un nombre de par con comillas rompía el objeto entero y la lista
    /// desaparecía de la pantalla.
    #[test]
    fn escapa_lo_que_romperia_el_json() {
        assert_eq!(escapa_json("sin nada"), "sin nada");
        // Comilla -> \"
        assert_eq!(escapa_json("di\"jo"), "di\\\"jo");
        // Barra invertida -> \\
        assert_eq!(escapa_json("a\\b"), "a\\\\b");
        // Saltos y tabuladores como secuencias, no como bytes crudos.
        assert_eq!(escapa_json("salto\n\t"), "salto\\n\\t");
        // Cualquier control, en \uXXXX.
        assert_eq!(escapa_json("\u{1}"), "\\u0001");
    }
}
