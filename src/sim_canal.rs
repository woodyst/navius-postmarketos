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
    caducar_espera, Absorcion, AlmacenPares, Canal, CargaAlmacen, CodigoError, ColaEmision,
    CtxDispositivo,
    Entrada, ErrorCuadro, ErrorEmision, Mensaje, Motivo, ParClaves, Pendiente,
    RolDispositivo, Salida, SesionGlobal, Suceso, TipoCtl, TOPE_MIRROR, VERSION_CANAL,
    CUADROS_POR_EVENTO, MAX_BUFER,
};
use rd_core::enlace::canal::clave::pin_seis_digitos;
use rd_core::enlace::canal::mensajes::{
    ErrorCtl, EstadoDispositivo, FilePush, FileReady, FileTrozo, Hello, PanelDecision, Relleno,
    SessionStart, Snapshot, TelLote,
};
use rd_core::enlace::canal::fichero::{self, DecisionPanel, Ficha};
use crate::sim_ficheros::{self, Evento, Inicio, Transferencia};
use rd_core::enlace::canal::streaming::{
    EfectoControl, EmisionFin, Entrega as EntregaFeed, ProgresoSesion, Rechazo, ReceptorTicks,
    Reproduccion, RETARDO_SIN_MEDIR, PROGRESO_CADA_MS,
};
use rd_core::enlace::canal::TROZO_MAX;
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
    //        4 error_tls (extra=digest sha256 hex del cert presentado),
    //        5 hay sitio en el cable (el emisor vacía su cola).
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
        // Banco de carga: mientras esté encendido, el temporizador despierta al
        // cebo aunque la cola de eventos esté vacía (es lo que hace latir).
        bool latido = false;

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
            // Hay sitio otra vez: el cebo vacía la cola de emisión de esta
            // conexión sin esperar al temporizador.
            QObject::connect(s, &QAbstractSocket::bytesWritten, [s, id](qint64) {
                if (!bomba) return;
                bomba->emitir(id, 5, QByteArray(), QByteArray());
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
                // Drenaje por tanda: el cebo procesa la cola completa. Con el
                // banco de carga encendido se le llama también sin eventos: el
                // `tick` sintético y el vaciado de las colas van por ahí.
                if (bomba->latido || !bomba->cola.isEmpty()) { bomba->cebo(bomba->ctx); }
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
        // El banco de carga muere con la puerta: nadie deja el temporizador
        // despertando al cebo sin escucha (sería un latido al vacío).
        bomba->latido = false;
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

    // Margen de bytes «en vuelo» por debajo del cual se encola otro cuadro.
    // 64 KiB: cuatro trozos de 16 KB, que es el máximo que el contrato deja a
    // `mirror`/`file`, y el búfer FIFO de Qt nunca crece sin control (spec 2.4).
    static const int MARGEN_ENVIO = 64 * 1024;

    // ¿Cabe otro cuadro en esta conexión? El criterio de QUÉ cuadro sale lo
    // tiene `rd-core`; aquí sólo se cuenta lo que Qt todavía no ha sacado.
    extern "C" int navius_canal_hay_sitio(quint64 id) {
        if (!bomba) return 0;
        for (QSslSocket *s : bomba->vivos) {
            if (bomba->ids.value(s, -1) == (qint64)id) {
                return s->bytesToWrite() < MARGEN_ENVIO ? 1 : 0;
            }
        }
        return 1; // conexión desconocida: que el emisor vacíe y se entere
    }

    extern "C" int navius_canal_en_vuelo(quint64 id) {
        if (!bomba) return 0;
        for (QSslSocket *s : bomba->vivos) {
            if (bomba->ids.value(s, -1) == (qint64)id) return (int)s->bytesToWrite();
        }
        return 0;
    }

    // Banco de carga (spec 2.4): mientras está activo el temporizador de 10 ms
    // llama al cebo aunque no haya eventos, que es lo que hace latir el `tick`
    // sintético a 10 Hz. Sin puerta abierta nadie lo enciende (lo decide Rust:
    // `banco_carga` exige la escucha y una sesión).
    extern "C" void navius_canal_latido(int activo) {
        if (!bomba) return;
        bomba->latido = activo != 0;
        if (bomba->reloj && !bomba->reloj->isActive()) bomba->reloj->start();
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
    fn navius_canal_hay_sitio(id: u64) -> i32;
    fn navius_canal_en_vuelo(id: u64) -> i32;
    fn navius_canal_latido(activo: i32);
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

/// Epoch ms: reloj de las sondas de sesión (AD-6) y de los desfases de cola.
fn ahora_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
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
    /// Cola de emisión de ESTA conexión (spec 2.4): cinco FIFO con tope y
    /// prioridad. La regla vive en rd-core; aquí sólo se vacía contra el cable.
    cola: ColaEmision,
    /// Receptor de la tanda en vivo (spec 2.5): decide la base del anclaje,
    /// cuenta los huecos y re-ancla. También es de rd-core; aquí sólo se le
    /// pasan los ticks y se enchufa lo que devuelve al feed de QML.
    receptor: ReceptorTicks,
    /// ms del último `session_progress` de esta conexión (contrato §4: 1 s).
    progreso_en_ms: i64,
    /// Lectura de la última emisión terminada o cortada, en texto. Con el
    /// receptor parado `emision_texto` volvería vacío y el humano perdería la
    /// cuenta de qué pasó justo al acabar.
    resumen_emision: Option<String>,
    /// Cuánta masa entró por `tick` y qué se hizo de ella (Story 2.7).
    masa: Masa,
    /// Transferencia de Fichero en curso en esta conexión (3.2a). El
    /// `.parcial` vive en disco; aquí sólo se guarda para no releer la ficha
    /// en cada trozo. `None` = no hay push en curso.
    fichero: Option<Transferencia>,
    /// Sesión LOCAL en reproducción (3.5): el feed lo mueve el Reproductor de
    /// QML, no el receptor de tanda. Las órdenes de reproducción del diseñador
    /// se enrutan a `orden_reproductor` en vez de al receptor (que las
    /// rechazaría por inactivo).
    sesion_local: bool,
}

/// Cuentas de la masa recibida por el canal de datos (Story 2.7, D5).
///
/// Hacen falta para poder decir «la tanda entró». `entregados` mide lo que salió
/// del feed hacia la navegación; entre lo que llega por el cable y eso hay dos
/// sitios donde la masa desaparece en silencio —un tick antes de sesión, un tick
/// que el receptor no puede leer— y sin contador propio no hay manera de
/// distinguir «no lo emití» de «me llegó y lo tiré». Lo que descarta la cola de
/// emisión (§3) no se cuenta aquí: ése ya tiene su `descartados`.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
struct Masa {
    /// Cuadros `tick` que entraron por el canal, se aceptaran o no.
    recibidos: u64,
    /// Iban fuera de sesión autenticada.
    rechazados: u64,
    /// El receptor no los pudo entregar (JSON ilegible, coordenada imposible).
    repudiados: u64,
    /// Bytes de payload de esos cuadros: lo que se fue por el sumidero.
    bytes: u64,
}

impl Masa {
    fn json(&self) -> String {
        format!(
            "{{\"recibidos\":{},\"rechazados\":{},\"repudiados\":{},\"bytes\":{}}}",
            self.recibidos, self.rechazados, self.repudiados, self.bytes
        )
    }
}

/// La línea de emisión que lee el humano, en español y en una sola forma. Con
/// el retardo sin medir se dice tal cual: un `0 ms` en esta pantalla se lee
/// «el cable es instantáneo» y no es eso lo que significa.
fn texto_emision(cabecera: &str, p: &ProgresoSesion) -> String {
    let huecos = if p.perdidos_total == 0 {
        "sin huecos".to_string()
    } else {
        format!("{} ticks perdidos", p.perdidos_total)
    };
    let retardo = if p.retardo_emision_ms == RETARDO_SIN_MEDIR {
        "retardo sin medir".to_string()
    } else {
        format!("retardo {} ms", p.retardo_emision_ms)
    };
    // Ni una suma ni una comparación de `n` aquí (D4: eso es de rd-core); lo que
    // se pinta es el contador del feed tal cual.
    // 2.6: el estado del reproduce se pinta tal cual lo informó el emisor. Un
    // teléfono anterior a 2.6 manda `factor_x100` ausente (`0`), y eso no es un
    // «1×» medido: se dice el ritmo sólo cuando lo declaró.
    let pausa = if p.en_pausa { " · en pausa" } else { "" };
    let ritmo = match p.factor_x100 {
        0 | 100 => String::new(),
        x => format!(" · ritmo {},{}×", x / 100, (x % 100) / 10),
    };
    format!(
        "{cabecera} · {} ticks entregados · {retardo} · {huecos}{pausa}{ritmo}",
        p.entregados
    )
}

/// Banco de carga de la prueba de saturación (spec 2.4). **Es banco, no
/// función**: sólo existe con la puerta abierta y con una sesión, y lo enciende
/// un comando del canal de Debug. 2.5 lo hereda como banco de ritmo.
struct Banco {
    /// Canal encharcado (`mirror`, `tel`, `file`…).
    canal: Canal,
    /// Contador del latido sintético (va por el canal `tick`).
    n: u64,
    /// ms del próximo latido.
    proximo_ms: i64,
    /// ms en que se apaga solo (nadie deja un banco encendido para siempre).
    vence_ms: i64,
    /// Latidos emitidos y cuadros de relleno encolados.
    latidos: u64,
    encolados: u64,
}

#[derive(Default)]
struct Estado {
    conexiones: std::collections::HashMap<u64, Conexion>,
    /// (PIN, segundo de caducidad).
    ventana_pin: Option<(String, i64)>,
    /// Única sesión admitida (AC3), con la espera de reconexión de §5. La dueña
    /// es la máquina de rd-core; aquí se guarda además la conexión que la
    /// sostiene para poder cortarla al revocar (AC4).
    sesion: Option<SesionGlobal>,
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
    /// Banco de carga de la prueba de saturación (sólo con la puerta abierta).
    banco: Option<Banco>,
    /// 3.2b: Ficheros que aterrizaron **por el cable** en esta ejecución. Es lo
    /// que decide si una decisión del humano se le cuenta al diseñador con
    /// `panel_decision`: lo que ya estaba en el directorio no es noticia suya.
    /// Se acota porque la pantalla no los enseña: sólo sirve para preguntar.
    recibidos_por_red: Vec<String>,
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
    /// Ticks que el feed lleva entregados (contador plano de control, D5). Lo
    /// enlaza `Main.qml` desde `SimGpsFeed.entregados`; aquí sólo se lee para
    /// contar en `session_progress` lo que de verdad salió por el puerto, no lo
    /// que se encoló.
    pub entregados_feed: qt_property!(i32; NOTIFY estado_changed),
    estado_changed: qt_signal!(),

    // ── Cable con el feed (spec 2.5, D5) ───────────────────────────────────
    /// Plan nuevo (primer tick o re-emisión): QML llama `cargar_ticks(tanda)` +
    /// `iniciar()`. El ancla del feed se fija ahí, en SU reloj.
    pub emision_iniciada: qt_signal!(tanda: QString),
    /// Siguiente tick: QML lo añade con `encolar_tanda`, que no re-ancla.
    pub ticks_llegados: qt_signal!(tanda: QString),
    /// La traza del diseñador llegó al final: la cola del feed se queda como
    /// está y se reproduce hasta el último tick. No se vacía ni se detiene.
    pub emision_terminada: qt_signal!(),
    /// Corte (enlace caído, `session_end`, puerta apagada o «Dejar de emitir»):
    /// QML vacía la cola del feed con `cargar_ticks("[]")` — **sin**
    /// `detener()`, que invalidaría el puerto y se llevaría por delante el
    /// último fix.
    pub emision_cortada: qt_signal!(),
    /// 2.6: plan nuevo dentro de la emisión en curso, por un `speed` o un `seek`.
    /// QML lo pasa a `simFeed.recargar(tanda)`, que re-ancla conservando la cuenta.
    pub emision_reanclada: qt_signal!(tanda: QString),
    /// 2.6: el diseñador mandó una orden de reproduce y el receptor ya decidió qué
    /// toca hacer con el feed. `Main.qml` es el único cable entre los dos (D5):
    /// `pausar`, `reanudar` o `vaciar_pendientes`. `parar` no emite nada.
    pub control_reproduccion: qt_signal!(accion: QString),
    /// 4.3: el diseñador mandó `tel_orden` (`suspend`/`resume`). QML corta o
    /// reanuda el drenaje del anillo; la grabación local NO se detiene.
    pub tel_orden: qt_signal!(orden: QString),
    /// 4.3: el diseñador pidió una instantánea (`snapshot_req`). QML compone
    /// el estado corriente y lo responde con `enviar_snapshot`.
    pub snapshot_pedida: qt_signal!(),
    /// 3.2a: un Fichero terminó de aterrizar y verificar su sha256. La 3.2b
    /// refresca la lista al oírlo (sin watcher ni sondeo, D5); la 3.2a lo deja
    /// como el único aviso de «hay fila nueva».
    pub fichero_recibido: qt_signal!(nombre: QString),
    /// 3.2a: el camino de `session_start` decidió arrancar un Fichero local.
    /// Es **el único sitio que inicia** (nada arranca solo). La 3.2b conecta
    /// esta señal al Reproductor y a la cola del feed, con la exclusividad del
    /// productor que ya vive en `Main.qml`.
    pub fichero_iniciado: qt_signal!(nombre: QString, sesion_id: QString),
    /// Orden de reproducción del diseñador sobre una sesión LOCAL (3.5):
    /// `pause`/`resume`/`speed`/`seek`/`stop`. El receptor de tanda está
    /// inactivo (el feed lo mueve el Reproductor de QML), así que la orden se
    /// pasa a QML en vez de al receptor. `v` es el factor ×1 (speed) y `t_ms`
    /// el instante dentro de la traza (seek).
    pub orden_reproductor: qt_signal!(op: QString, v: f64, t_ms: i64),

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
        self.parar_banco();
        // 2.5: apagar la puerta suelta la emisión (AD-19) y avisa a QML para
        // que vacíe la cola del feed. Se hace ANTES de tirar las conexiones,
        // que es donde vive el receptor.
        let con_emision: Vec<u64> = {
            let e = self.estado.borrow();
            e.conexiones
                .iter()
                .filter(|(_, c)| c.receptor.activo())
                .map(|(id, _)| *id)
                .collect()
        };
        for cid in con_emision {
            self.parar_emision(cid);
        }
        unsafe { navius_canal_dejar_de_escuchar() };
        self.escuchando = false;
        {
            let mut e = self.estado.borrow_mut();
            // §5: la espera de 30 s de un par caído se muere aquí, al instante
            // (como la sesión viva): apagar la puerta no deja reservas vivas.
            if e.sesion.as_ref().map(|s| s.reservada()).unwrap_or(false) {
                eprintln!("[canal] sesión reservada soltada al desactivar (contrato §5)");
            }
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
        // Aquí **no** se toca el estado del protocolo: es un getter al que la
        // pantalla llama cada segundo, y vencer la reserva desde el pintado
        // puede reentrar (el `estado_changed` conecta con QML, y QML vuelve a
        // preguntar con este mismo método). El `caducar_sesion` del bombeo
        // (cada 10 ms) ya se ocupa, y ése no depende de que haya una pantalla
        // mirando.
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

    /// Estado de la cola de emisión (bytes, descartados, desfase, `tel_dropped`)
    /// de la conexión que tiene la sesión. Es la lectura de la prueba de
    /// saturación de 2.4: el mismo JSON que enseña el diseñador.
    pub cola_json: qt_method!(fn cola_json(&self) -> QString {
        let e = self.estado.borrow();
        let elegida = e
            .sesion_conexion
            .and_then(|id| e.conexiones.get_key_value(&id))
            .or_else(|| e.conexiones.iter().next());
        match elegida {
            Some((id, con)) => {
                // Lo que Qt aún no ha sacado al cable va dentro del estado, no
                // pegado a mano: la diferencia entre «pendiente» (aquí no
                // salió) y «en vuelo» (el cable no lo tragó) es justo lo que en
                // 2.3 no tenía tope, y las dos pantallas leen el mismo campo.
                let mut est = con.cola.estado();
                est.en_vuelo_bytes = unsafe { navius_canal_en_vuelo(*id) }.max(0) as usize;
                QString::from(est.json())
            }
            None => QString::from(
                "{\"pendiente_bytes\":0,\"en_vuelo_bytes\":0,\"descartados\":0,\"tel_dropped\":0,\"desfase_ms\":0,\"canales\":[]}",
            ),
        }
    }),

    /// Cuánta masa entró por el canal de datos de la conexión con la sesión, y qué
    /// se hizo de ella (Story 2.7). Es la pareja de `cola_json`: aquélla cuenta lo
    /// que sale del teléfono, ésta lo que entra.
    pub masa_json: qt_method!(fn masa_json(&self) -> QString {
        let e = self.estado.borrow();
        let elegida = e
            .sesion_conexion
            .and_then(|id| e.conexiones.get(&id))
            .or_else(|| e.conexiones.values().next());
        QString::from(match elegida {
            Some(con) => con.masa.json(),
            None => Masa::default().json(),
        })
    }),

    /// Offset y RTT de la sesión (AD-6), medidos con las sondas de esta
    /// conexión. Lo mismo que enseña el diseñador, del mismo código.
    pub reloj_json: qt_method!(fn reloj_json(&self) -> QString {
        let e = self.estado.borrow();
        let vista = e
            .sesion_conexion
            .and_then(|id| e.conexiones.get(&id))
            .or_else(|| e.conexiones.values().next());
        match vista {
            Some(con) => QString::from(con.rol.reloj().json()),
            None => QString::from("{\"offset_ms\":0,\"rtt_ms\":0,\"muestras\":0,\"completa\":false}"),
        }
    }),

    /// ¿La sesión está reservada a un par caído (§5)? Es la respuesta a «¿por
    /// qué me dice `busy` si no hay nadie conectado?».
    pub sesion_reservada: qt_method!(fn sesion_reservada(&self) -> bool {
        self.estado
            .borrow()
            .sesion
            .as_ref()
            .map(|s| s.reservada())
            .unwrap_or(false)
    }),

    /// 4.3: ¿hay sesión con el diseñador? Lo sondea el Timer del drenaje.
    pub hay_sesion: qt_method!(fn hay_sesion(&self) -> bool {
        self.estado.borrow().sesion_conexion.is_some()
    }),

    /// 4.3: encola un lote de Telemetría por `Canal::Tel` (el drenaje del
    /// anillo lo llama QML cada ~250 ms; QML es el único orquestador). La cola
    /// ya está acotada a 4 MB con `tel_dropped` en rd-core: si se llena, se
    /// tiran los lotes viejos y el diseñador se entera — aquí no se decide
    /// nada (AD-14). Devuelve "" o el motivo en español.
    pub enviar_tel: qt_method!(fn enviar_tel(&mut self, datos: QString) -> QString {
        if self.ocupado() {
            return QString::from("el canal está drenando; el lote se reintentará");
        }
        let id = match self.estado.borrow().sesion_conexion {
            Some(id) => id,
            None => return QString::from("sin sesión con el diseñador: no hay a quién mandar telemetría"),
        };
        let msg = Mensaje::TelLote(TelLote { datos: datos.to_string() });
        self.enviar(id, &msg);
        QString::from("")
    }),

    /// 4.3: responde una `snapshot_req` con el estado corriente (FR-32).
    /// `datos` es el JSON que compone QML (estado del canal, navegación,
    /// mapa y elementos accionables).
    pub enviar_snapshot: qt_method!(fn enviar_snapshot(&mut self, datos: QString) -> QString {
        if self.ocupado() {
            return QString::from("el canal está drenando; la instantánea se reintentará");
        }
        let id = match self.estado.borrow().sesion_conexion {
            Some(id) => id,
            None => return QString::from("sin sesión con el diseñador"),
        };
        let msg = Mensaje::Snapshot(Snapshot { datos: datos.to_string() });
        self.enviar(id, &msg);
        QString::from("")
    }),

    /// 3.2a: la lista de Ficheros del dispositivo, en JSON. La lista **es el
    /// directorio** (D5): se relee al abrir la sección, al llegar un
    /// `fichero_recibido` y tras descartar; no hay índice ni sondeo.
    pub ficheros_json: qt_method!(fn ficheros_json(&self) -> QString {
        QString::from(lista_json(&sim_ficheros::directorio()))
    }),

    /// 3.2b: la ruta absoluta de un Fichero listado (`""` si ya no está o el
    /// nombre no vale). QML no compone rutas a mano: el directorio manda aquí.
    pub ruta_fichero: qt_method!(fn ruta_fichero(&self, nombre: QString) -> QString {
        QString::from(
            sim_ficheros::ruta(&sim_ficheros::directorio(), &nombre.to_string())
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )
    }),

    /// 3.2b: ¿la cola del feed la tiene el canal **emitiendo**? Es la misma
    /// pregunta que se hace `session_start` para el arranque local (un solo
    /// productor) y **no** la de `estado_json`, que dice si hay sesión: con el
    /// diseñador conectado y quieto un Fichero sí puede sonar — es justo el
    /// gesto «enviar e iniciar». La respuesta vive en el receptor de ticks
    /// (`receptor.activo()`), el mismo sitio que mira el arranque local.
    pub sostiene_la_cola: qt_method!(fn sostiene_la_cola(&self) -> bool {
        self.estado
            .borrow()
            .conexiones
            .values()
            .any(|c| c.receptor.activo())
    }),

    /// 3.2b: contar al diseñador la decisión que tomó el humano (`panel_decision`,
    /// tipo 21). La acción local —abrir y encolar por el camino de `reproduce`,
    /// o borrar del dispositivo (D6)— la hace QML, que es donde viven el
    /// Reproductor y la cola única; esto sólo cuenta lo decidido, y sólo si el
    /// Fichero llegó por el cable en esta ejecución.
    ///
    /// Devuelve `""` o la nota que la pantalla tiene que decir. Que no haya a
    /// quién contarlo **no** deshace la decisión: se anota y se sigue.
    pub decidir_fichero: qt_method!(fn decidir_fichero(&mut self, nombre: QString, decision: QString) -> QString {
        if self.ocupado() {
            return QString::from("el canal está atendiendo; reintenta en un instante");
        }
        let cual = decision.to_string();
        let Some(cual) = decision_de_texto(&cual) else {
            return QString::from(format!("«{cual}» no es una decisión del panel"));
        };
        let nombre = nombre.to_string();
        if !decision_se_cuenta(&self.estado.borrow().recibidos_por_red, &nombre) {
            // Un Fichero que ya estaba en el directorio no es noticia suya.
            return QString::from("");
        }
        let con = {
            let e = self.estado.borrow();
            e.sesion_conexion
                .filter(|id| e.conexiones.contains_key(id))
                .or_else(|| {
                    e.conexiones
                        .iter()
                        .find(|(_, c)| c.rol.sesion().is_some())
                        .map(|(id, _)| *id)
                })
        };
        let Some(id) = con else {
            eprintln!("[canal] panel_decision: «{nombre}» no se cuenta, no hay sesión");
            return QString::from("el diseñador ya no está: la decisión se queda en el teléfono");
        };
        eprintln!(
            "[canal] panel_decision: «{nombre}» → {}",
            texto_decision(cual)
        );
        self.enviar(
            id,
            &Mensaje::PanelDecision(PanelDecision {
                nombre,
                decision: cual,
            }),
        );
        QString::from("")
    }),

    /// 3.2a: descartar definitivamente un Fichero (D6: borra del dispositivo).
    /// Devuelve `""` o el motivo en español para el panel de la 3.2b.
    pub descartar_fichero: qt_method!(fn descartar_fichero(&mut self, nombre: QString) -> QString {
        if self.ocupado() {
            return QString::from("el canal está atendiendo; reintenta en un instante");
        }
        let nombre = nombre.to_string();
        match sim_ficheros::descartar(&sim_ficheros::directorio(), &nombre) {
            Ok(()) => {
                eprintln!("[canal] Fichero descartado: {nombre}");
                self.estado_changed();
                QString::from("")
            }
            Err(e) => QString::from(e),
        }
    }),

    /// Estado del banco de carga en texto plano (`""` si no corre). Con la
    /// puerta cerrada no hay banco y esto es siempre vacío.
    pub banco_texto: qt_method!(fn banco_texto(&self) -> QString {
        let e = self.estado.borrow();
        match e.banco.as_ref() {
            Some(b) => QString::from(format!(
                "banco: {} · {} latidos a 10 Hz · {} cuadros de relleno",
                b.canal.nombre(),
                b.latidos,
                b.encolados
            )),
            None => QString::from(""),
        }
    }),

    /// Estado de la emisión en vivo que llega del diseñador, en texto plano y
    /// español para la sección de Debug (`""` si no hay emisión). Es la línea
    /// que el humano mira mientras el diseñador manda ticks.
    pub emision_texto: qt_method!(fn emision_texto(&self) -> QString {
        let e = self.estado.borrow();
        // La conexión con emisión en marcha; si ya terminó, la que guardó la
        // última lectura (mientras siga siendo su sesión).
        let con = match e.sesion_conexion {
            Some(id) => e.conexiones.get(&id),
            None => e.conexiones.values().find(|c| c.receptor.activo()),
        };
        let Some(con) = con else {
            return QString::from("");
        };
        let entregados = self.entregados_feed.max(0) as usize;
        if !con.receptor.informa_aun() {
            return QString::from(con.resumen_emision.clone().unwrap_or_default());
        }
        let cabecera = if con.receptor.activo() {
            "emisión en curso"
        } else {
            // Aviso recibido y cola por agotarse: se sigue contando.
            "emisión terminada, entregando la cola"
        };
        let p = con.receptor.progreso(
            con.rol.sesion().unwrap_or(""),
            entregados,
            con.rol.reloj().desfase_medido(),
        );
        QString::from(texto_emision(cabecera, &p))
    }),

    /// Banco de carga (spec 2.4, decisión del 21/11): `carga <canal> <kiB>`
    /// encharca la cola de ese canal y arranca el latido sintético a 10 Hz por
    /// `tick`, para medir desde el diseñador que un tick no espera detrás de
    /// megas de payload. **Sólo existe con la puerta abierta y una sesión**: sin
    /// esas dos cosas devuelve el motivo y no hace nada. `kiB <= 0` lo para.
    pub banco_carga: qt_method!(fn banco_carga(&mut self, canal: QString, kib: i32) -> QString {
        if self.ocupado() {
            return QString::from("el canal está atendiendo; reintenta en un instante");
        }
        self.asegurar_inicializado();
        if kib <= 0 {
            let habia = self.estado.borrow().banco.is_some();
            self.parar_banco();
            return QString::from(if habia { "banco: parado" } else { "banco: no estaba corriendo" });
        }
        if !self.escuchando {
            return QString::from("banco: la puerta del diseñador está cerrada (no existe banco)");
        }
        let id = match self.estado.borrow().sesion_conexion {
            Some(id) => id,
            None => return QString::from("banco: sin sesión con el diseñador, no hay a quién medir"),
        };
        let nombre = canal.to_string().to_lowercase();
        let c = match nombre.trim() {
            "mirror" => Canal::Mirror,
            "tel" => Canal::Tel,
            "file" => Canal::File,
            // `ctl` y `tick` no son canales de prueba: el contrato dice que no
            // se descartan, así que encharcarlos es una orden imposible. Y
            // llenar `ctl` corta además la conexión (rebosarlo es error de
            // protocolo), con un rechazo registrado contra el diseñador por algo
            // que habríamos hecho nosotros.
            "tick" => {
                return QString::from(
                    "banco: «tick» no se puede encharcar (nunca se descarta; el latido de prueba va solo)",
                )
            }
            "ctl" => {
                return QString::from(
                    "banco: «ctl» no se puede encharcar (rebosarlo es error de protocolo y cortaría la sesión medida)",
                )
            }
            otro => {
                return QString::from(format!(
                    "banco: canal «{otro}» no existe (mirror, tel, file)"
                ))
            }
        };
        // Techo: el doble del tope del espejo. Pasado eso la cola ya está llena
        // y descartando, así que seguir encolando sólo congela el hilo del
        // bombeo sin añadir ninguna medición.
        const KIB_MAX: i32 = ((2 * TOPE_MIRROR) / 1024) as i32;
        if kib > KIB_MAX {
            return QString::from(format!(
                "banco: {kib} KiB es demasiado (máximo {KIB_MAX} KiB: por encima la cola ya está llena y descartando)"
            ));
        }
        let encolados = self.encolar_relleno(id, c, (kib as usize) * 1024);
        self.arrancar_banco(id, c);
        {
            let mut e = self.estado.borrow_mut();
            if let Some(b) = e.banco.as_mut() {
                b.encolados = encolados as u64;
            }
        }
        eprintln!(
            "[canal] banco: {} KiB en {} ({} cuadros de relleno) + latido 10 Hz 30 s",
            kib,
            c.nombre(),
            encolados
        );
        QString::from(format!(
            "banco: {} KiB en {} ({} cuadros) · latido 10 Hz 30 s",
            kib,
            c.nombre(),
            encolados
        ))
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
            // §5: si la sesión estaba RESERVADA a este par (sin conexión que la
            // sostenga), la revocación la suelta aquí mismo. Si no, seguiría
            // ocupada 30 s por alguien que ya no está emparejado.
            if e.sesion_conexion.is_none()
                && e.sesion.as_ref().map(|s| s.huella == h).unwrap_or(false)
            {
                eprintln!("[canal] revocación: se suelta la sesión reservada de ese par");
                e.sesion = None;
            }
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
            // Sin pares no hay a quién reservarle nada (§5).
            if e.sesion_conexion.is_none() {
                e.sesion = None;
            }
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
        // Lo que no viene de un mensaje: la reserva de §5 que vence, el latido
        // del banco y el `session_progress` de la emisión (el temporizador del
        // shim despierta al cebo cuando hay banco o emisión encendidos).
        self.caducar_sesion();
        self.latir();
        self.progresar();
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

    /// Suelta la sesión cuyo plazo de 30 s venció. Se llama en el drenaje y en
    /// cada lectura de estado: la reserva no puede durar más porque nadie se
    /// conecte (§5).
    fn caducar_sesion(&mut self) {
        let ahora = ahora_s();
        let vencida = {
            let mut e = self.estado.borrow_mut();
            caducar_espera(&mut e.sesion, ahora)
        };
        if let Some(huella) = vencida {
            eprintln!("[canal] la reserva de la sesión de {huella} venció (30 s)");
            {
                let mut e = self.estado.borrow_mut();
                e.sesion_conexion = None;
            }
            self.sincronizar_propiedades();
            self.estado_changed();
        }
    }

    /// Encharca la cola del canal con cuadros de relleno marcados. Devuelve
    /// cuántos metió. Los trozos son de 16 KB en `mirror`/`file` y más pequeños
    /// en el resto: lo que el contrato deja (§3).
    fn encolar_relleno(&mut self, id: u64, canal: Canal, bytes: usize) -> usize {
        let trozo = if matches!(canal, Canal::Mirror | Canal::File) {
            TROZO_MAX - 128
        } else {
            4096
        };
        let mut metidos = 0usize;
        let mut total = 0usize;
        while total < bytes {
            let carga = Relleno {
                n: metidos as u64,
                ts_ms: ahora_ms(),
                relleno: "x".repeat(trozo),
            };
            let (tipo, payload) = Mensaje::Relleno(carga).serializar();
            let sec = {
                let mut e = self.estado.borrow_mut();
                let sec = e.secuencia;
                e.secuencia = sec.wrapping_add(1);
                sec
            };
            let cuadro = encuadrar(tipo, canal, sec, &payload);
            let ahora = ahora_ms();
            let puesto = {
                let mut e = self.estado.borrow_mut();
                match e.conexiones.get_mut(&id) {
                    Some(con) => con
                        .cola
                        .encolar(Pendiente::nuevo(canal, sec, cuadro, ahora), ahora),
                    None => return metidos,
                }
            };
            match puesto {
                Ok(()) => {
                    metidos += 1;
                    total += payload.len();
                    // El banco se para si la cola no admite más: `ctl` y `tick`
                    // avisan en vez de descartar y no hay nada que medir ahí.
                }
                Err(_) => break,
            }
        }
        metidos
    }

    fn arrancar_banco(&mut self, id: u64, canal: Canal) {
        let ahora = ahora_ms();
        {
            let mut e = self.estado.borrow_mut();
            e.banco = Some(Banco {
                canal,
                n: 0,
                proximo_ms: ahora,
                // 30 s: lo que dura una medición de ritmo sin dejar el banco
                // encendido para siempre en un teléfono ajeno.
                vence_ms: ahora + 30_000,
                latidos: 0,
                encolados: 0,
            });
        }
        self.refrescar_latido();
        self.vaciar(id);
        self.estado_changed();
    }

    fn parar_banco(&mut self) {
        let habia = {
            let mut e = self.estado.borrow_mut();
            e.banco.take().is_some()
        };
        self.refrescar_latido();
        if habia {
            eprintln!("[canal] banco: parado");
            self.estado_changed();
        }
    }

    /// Latido del banco: un cuadro de `tick` cada 100 ms (10 Hz) mientras dure.
    fn latir(&mut self) {
        let ahora = ahora_ms();
        let (id, vencido) = {
            let e = self.estado.borrow();
            match e.banco.as_ref() {
                Some(b) => (e.sesion_conexion, ahora >= b.vence_ms),
                None => return,
            }
        };
        if vencido {
            self.parar_banco();
            return;
        }
        let toca = {
            let e = self.estado.borrow();
            match e.banco.as_ref() {
                Some(b) => ahora >= b.proximo_ms,
                None => false,
            }
        };
        if !toca {
            return;
        }
        let Some(id) = id else {
            self.parar_banco();
            return;
        };
        let n = {
            let mut e = self.estado.borrow_mut();
            match e.banco.as_mut() {
                Some(b) => {
                    // Se avanza de 100 en 100 ms; si el hilo se durmió, se salta
                    // los latidos atrasados en vez de soltarlos en tromba (el
                    // banco mide el cable, no el sueño del sistema).
                    b.proximo_ms = (ahora / 100 + 1) * 100;
                    // El número va por **ranura debida** (una cada 100 ms desde
                    // el epoch), no por latido emitido. Numerar sólo lo que sale
                    // hace que un salto del hilo no deje hueco y que el contador
                    // de «ticks perdidos» del otro extremo sea 0 por
                    // construcción: un chequeo incapaz de fallar no demuestra
                    // que el tick llegue a su ritmo.
                    b.n = (ahora / 100) as u64;
                    b.latidos += 1;
                    b.n
                }
                None => return,
            }
        };
        let carga = Relleno {
            n,
            ts_ms: ahora,
            relleno: "latido".into(),
        };
        let (tipo, payload) = Mensaje::Relleno(carga).serializar();
        self.enviar_canal(id, Canal::Tick, tipo, &payload);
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
            sesion_id: e.sesion.as_ref().map(|s| s.sesion_id.clone()),
            version_navius: e.version.clone(),
            huella_dispositivo: e.huella_propia.clone(),
        }
    }

    fn enviar(&mut self, id: u64, msg: &Mensaje) {
        let sobre = msg.sobre();
        self.enviar_canal(id, sobre.canal, sobre.tipo, &sobre.carga);
    }

    /// Encola un cuadro en la conexión y, si el cable tiene sitio, lo saca.
    /// La prioridad (`tick > ctl > tel > file > mirror`) y los topes son de
    /// `ColaEmision`: aquí no se decide nada (AD-14).
    fn enviar_canal(&mut self, id: u64, canal: Canal, tipo: TipoCtl, carga: &[u8]) {
        let sec = {
            let mut e = self.estado.borrow_mut();
            let sec = e.secuencia;
            e.secuencia = sec.wrapping_add(1);
            sec
        };
        let bytes = encuadrar(tipo, canal, sec, carga);
        let ahora = ahora_ms();
        let puesto = {
            let mut e = self.estado.borrow_mut();
            match e.conexiones.get_mut(&id) {
                Some(con) => con
                    .cola
                    .encolar(Pendiente::nuevo(canal, sec, bytes, ahora), ahora),
                // Conexión ya caída: no hay dónde encolar y no hay nada que
                // decir. `disconnected` trae la noticia.
                None => return,
            }
        };
        match puesto {
            Ok(()) => {}
            Err(ErrorEmision::CtlDesbordado { bytes }) => {
                // §3: `ctl` no se descarta; pasarse es error de protocolo. La
                // cola se tira antes de avisar (el aviso también va por `ctl`).
                eprintln!("[canal] cola de ctl desbordada ({bytes} B): cierre por protocolo");
                {
                    let mut e = self.estado.borrow_mut();
                    if let Some(con) = e.conexiones.get_mut(&id) {
                        con.cola.limpiar();
                    }
                }
                self.enviar(id, &Mensaje::Error(ErrorCtl {
                    code: CodigoError::protocolo,
                    mensaje: "la cola de control del teléfono se desbordó".into(),
                    que_hacer: "reiniciar el canal".into(),
                    sesion_en_curso: None,
                }));
                let ip = self.con_ip(id);
                self.rechazar(&ip, Motivo::Protocolo, Some("cola de ctl desbordada"));
                unsafe { navius_canal_cerrar(id) };
                return;
            }
            Err(ErrorEmision::TickDesbordado { bytes }) => {
                // El tick no se descarta nunca (SM-C3): si no cabe, el enlace
                // lleva rato muerto.
                eprintln!("[canal] cola de tick desbordada ({bytes} B): enlace muerto");
                let ip = self.con_ip(id);
                self.rechazar(&ip, Motivo::Protocolo, Some("cola de tick desbordada"));
                unsafe { navius_canal_cerrar(id) };
                return;
            }
            Err(err @ ErrorEmision::TrozoDemasiado { .. }) => {
                eprintln!("[canal] cuadro no encolado: {err:?}");
            }
        }
        self.vaciar(id);
    }

    /// Saca la cola de esta conexión mientras el socket tenga sitio. La regla
    /// (prioridad, cuándo parar y qué hacer con un cuadro que no salió) vive en
    /// `ColaEmision::vaciar_con`, en rd-core; aquí sólo se presta el sitio del
    /// cable y la escritura.
    fn vaciar(&mut self, id: u64) {
        // La escritura parcial se decide fuera del préstamo del mapa:
        // `navius_canal_cerrar` no puede correr con `estado` pedido.
        let mut parcial = false;
        {
            let mut e = self.estado.borrow_mut();
            if let Some(con) = e.conexiones.get_mut(&id) {
                con.cola.vaciar_con(
                    ahora_ms(),
                    || unsafe { navius_canal_hay_sitio(id) } != 0,
                    |bytes| {
                        let rc =
                            unsafe { navius_canal_enviar(id, bytes.as_ptr(), bytes.len() as i32) };
                        if rc > 0 {
                            parcial = true;
                        }
                        rc == 0
                    },
                );
            }
        }
        if parcial {
            // Media escritura: el cuadro quedó partido en el cable, y ahí no hay
            // reanudación posible.
            eprintln!("[canal] escritura parcial en {id}: se corta");
            unsafe { navius_canal_cerrar(id) };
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
            // 5: el cable se vació; hay sitio para otro cuadro de la cola.
            5 => self.vaciar(id),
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
                cola: ColaEmision::nueva(),
                receptor: ReceptorTicks::nuevo(),
                sesion_local: false,
                progreso_en_ms: 0,
                resumen_emision: None,
                masa: Masa::default(),
                fichero: None,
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
        // 2.5: ¿estaba emitiendo esta conexión? Se mira ANTES de la caída, que
        // borra la conexión del mapa (y con ella el receptor): si se mirara
        // después, el feed se quedaría con la tanda a medias y el diseñador sin
        // el aviso de que aquí ya no entra nada.
        let emitiendo = {
            let e = self.estado.borrow();
            e.conexiones
                .get(&id)
                .map(|c| c.receptor.activo())
                .unwrap_or(false)
        };
        let reservada = {
            let mut e = self.estado.borrow_mut();
            caida_de_conexion(&mut e, id, ahora_s(), ahora_ms())
        };
        // Cuesta un `eprintln!` y responde a la pregunta que el humo no
        // contestaba: qué pasó con la sesión global al caerse una conexión.
        eprintln!(
            "[canal] desconexión con {id} (sesión global reservada 30 s: {reservada})"
        );
        if self.estado.borrow().banco.is_some() {
            // El banco vive pegado a la sesión que lo pidió: sin conexión no
            // hay a quién mandarle latidos.
            self.parar_banco();
        }
        // 2.5: con el enlace caído QML vacía la cola del feed — SIN `detener()`:
        // el puerto conserva el último fix, que es lo que hace Navius ante una
        // pérdida real de señal. La conexión (y su receptor) ya no está, así que
        // se avisa sin buscarla.
        if emitiendo {
            self.avisar_fin_emision(true);
        }
        self.sincronizar_propiedades();
        self.estado_changed();
    }

    fn on_datos(&mut self, id: u64, bytes: &[u8]) {
        // El cuadro entero (canal y secuencia incluidos): en 2.3 se tiraban y
        // el receptor no sabía de qué cola venía cada cuadro (spec 2.4).
        let mut cuadros: Vec<rd_core::enlace::canal::Cuadro> = Vec::new();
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
                        Absorcion::Cuadro(c) => cuadros.push(*c),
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
        for c in cuadros {
            // El banco de carga manda cientos de cuadros por segundo y una
            // emisión manda uno por tick: contarlos en la bitácora la haría
            // inservible (y al teléfono, lento). Son datos, no conversación.
            if !matches!(c.tipo, TipoCtl::Relleno | TipoCtl::Tick | TipoCtl::FileTrozo) {
                eprintln!(
                    "[canal] con {id} ← {:?} por {} ({} bytes)",
                    c.tipo,
                    c.canal.nombre(),
                    c.carga.len()
                );
            }
            self.on_mensaje(id, c);
        }
    }

    /// Traduce un cuadro recibido a `Mensaje` y se lo pasa a la máquina de
    /// rd-core. Aquí no hay ninguna decisión de protocolo: sólo analizar,
    /// llamar y aplicar lo que salió.
    fn on_mensaje(&mut self, id: u64, cuadro: rd_core::enlace::canal::Cuadro) {
        let ip = self.con_ip(id);
        let msg = match Mensaje::analizar_cuadro(&cuadro) {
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
        // 2.5: los tipos de datos se resuelven AQUÍ, sin pasar por la máquina de
        // fases (`RolDispositivo` no sabe de ticks y no tiene por qué). El
        // código de cuadro ya comprobó que un `tick` venga por su canal.
        if let Mensaje::Tick(t) = &msg.mensaje {
            // Los bytes se cuentan aquí, que es el último sitio donde el cuadro
            // entero está a mano (Story 2.7): `masa.bytes` es lo que entró, se
            // acepte o no.
            if let Some(con) = self.estado.borrow_mut().conexiones.get_mut(&id) {
                con.masa.recibidos += 1;
                con.masa.bytes += cuadro.carga.len() as u64;
            }
            self.on_tick(id, t.clone());
            return;
        }
        if let Mensaje::EmisionFin(fin) = &msg.mensaje {
            self.on_emision_fin(id, fin.clone());
            return;
        }
        if let Mensaje::Reproduccion(orden) = &msg.mensaje {
            self.on_control(id, orden.clone());
            return;
        }
        // 3.2a: el Fichero se resuelve AQUÍ, antes de la máquina de fases
        // (igual que 14/16/17). Si llegara a `rol`, su rama `otro => cerrar`
        // tiraría una sesión viva por un trozo — que es justo lo que la
        // historia prohíbe.
        if let Mensaje::FilePush(push) = &msg.mensaje {
            self.on_file_push(id, push.clone());
            return;
        }
        if let Mensaje::FileTrozo(trozo) = &msg.mensaje {
            self.on_file_trozo(id, trozo.clone());
            return;
        }
        if let Mensaje::SessionStart(arranque) = &msg.mensaje {
            self.on_session_start(id, arranque.clone());
            return;
        }
        // 4.3: las órdenes de Telemetría y la petición de instantánea se
        // resuelven AQUÍ, antes de la máquina de fases (igual que 14/16/17):
        // `rol` no las conoce y su rama `otro` cortaría la sesión. El
        // anillo local sigue grabando SEA CUAL sea la orden (FR-33).
        if let Mensaje::TelOrden(orden) = &msg.mensaje {
            self.tel_orden(QString::from(orden.orden.clone()));
            return;
        }
        if matches!(msg.mensaje, Mensaje::SnapshotReq) {
            self.snapshot_pedida();
            return;
        }
        if matches!(msg.mensaje, Mensaje::FileReady(_) | Mensaje::PanelDecision(_)) {
            // Tipos del dispositivo hacia el diseñador: si llegan aquí es un
            // emisor confundido. No se corta la sesión por un mensaje que no
            // toca la fase; se anota y se sigue.
            eprintln!("[canal] mensaje de fichero en dirección contraria: se ignora");
            return;
        }
        self.tratar(id, msg);
    }

    /// Un tick de streaming del diseñador: al receptor, y de ahí al feed por
    /// señales (D5). Fuera de una sesión autenticada no entra: sería posición
    /// inyectada por un canal que aún no ha probado quién es.
    fn on_tick(&mut self, id: u64, t: rd_core::enlace::canal::streaming::Tick) {
        let entrega = {
            let mut e = self.estado.borrow_mut();
            let Some(con) = e.conexiones.get_mut(&id) else { return };
            if con.rol.sesion().is_none() {
                con.masa.rechazados += 1;
                None
            } else {
                Some(con.receptor.recibir(&t, ahora_ms()))
            }
        };
        match entrega {
            None => {
                // Un tick sin sesión es protocolo: el registro está cerrado y
                // los datos no se aceptan antes de saber con quién se habla.
                let ip = self.con_ip(id);
                self.rechazar(&ip, Motivo::Protocolo, Some("tick sin sesión"));
                self.enviar(
                    id,
                    &Mensaje::Error(ErrorCtl {
                        code: CodigoError::protocolo,
                        mensaje: "tick fuera de sesión".into(),
                        que_hacer: "abrir sesión antes de emitir".into(),
                        sesion_en_curso: None,
                    }),
                );
                unsafe { navius_canal_cerrar(id) };
            }
            Some(Err(razon)) => {
                if let Some(con) = self.estado.borrow_mut().conexiones.get_mut(&id) {
                    con.masa.repudiados += 1;
                }
                // El tick no se puede entregar (coordenada imposible, etc.).
                // **No se toca el feed**: el plan que hubiera sigue intacto y
                // el fallo queda en el registro, que es lo que pide la matriz
                // de 2.5 («JSON inválido: no se toca el feed»).
                eprintln!("[canal] tick {} descartado sin tocar el feed: {razon}", t.n);
                let ip = self.con_ip(id);
                self.rechazar(&ip, Motivo::Protocolo, Some(&format!("tick ilegible: {razon}")));
            }
            Some(Ok(EntregaFeed::Iniciar(tanda))) => {
                // Plan nuevo: QML hace `cargar_ticks` + `iniciar`, y el ancla
                // del feed queda en SU reloj (con el pre-buffer ya dentro).
                self.emision_iniciada(QString::from(tanda));
                self.refrescar_latido();
                self.estado_changed();
            }
            Some(Ok(EntregaFeed::Reanclar(tanda))) => {
                // Plan nuevo dentro de la MISMA emisión (2.6: `speed`, `seek`). Va
                // por su propia señal porque el feed tiene que hacer algo distinto:
                // `recargar` re-ancla y tira lo pendiente **sin** poner a cero
                // `entregados`. Mandarle `emision_iniciada` reiniciaría la cuenta a
                // mitad de emisión, y el diseñador vería retroceder su progreso.
                self.emision_reanclada(QString::from(tanda));
                self.refrescar_latido();
                self.estado_changed();
            }
            Some(Ok(EntregaFeed::Anadir(tanda))) => self.ticks_llegados(QString::from(tanda)),
            // Tick del ritmo viejo que llegó después del `ctl` que lo cortó (2.6
            // D3): el receptor ya decidió tirarlo por su `n`. No se toca el feed, y
            // no se registra: es el caso normal cuando el `ctl` se adelanta, y cada
            // línea por tick sería llenar la bitácora de algo que no es un problema.
            Some(Ok(EntregaFeed::Descartado)) => {}
        }
    }

    /// Una orden de reproduce (2.6). La decisión es de `ReceptorTicks` (AD-14);
    /// aquí sólo se traduce el efecto al feed y se contesta el rechazo.
    ///
    /// El `ctl` viaja por delante del `tick`, así que puede llegar antes que los
    /// ticks del ritmo viejo: el receptor los tira por su `n`
    /// (`Entrega::Descartado`), no este armazón a ojo.
    fn on_control(&mut self, id: u64, orden: Reproduccion) {
        let efecto = {
            let mut e = self.estado.borrow_mut();
            let Some(con) = e.conexiones.get_mut(&id) else { return };
            if con.rol.sesion().is_none() {
                Err(Rechazo::nuevo(
                    Reproduccion::M_SIN_EMISION,
                    "sin sesión no hay emisión que gobernar",
                ))
            } else if !con.receptor.activo() && con.sesion_local {
                // Sesión local en reproducción: el feed lo mueve QML. La
                // orden se pasa allí (pause/resume/speed/seek/stop sobre el
                // Reproductor) y se contesta sin tocar el receptor.
                let v = orden.v.unwrap_or(1.0);
                let t = orden.t_ms.unwrap_or(0);
                drop(e);
                self.orden_reproductor(
                    QString::from(orden.op.clone()),
                    v,
                    t,
                );
                eprintln!("[canal] reproduce «{}» pasada al reproductor local", orden.op);
                return;
            } else {
                let r = con.receptor.control(&orden, ahora_ms());
                if r.is_ok() {
                    // El siguiente informe no espera al segundo que toca: se suelta
                    // en el próximo latido (≤10 ms). El diseñador mide con ese
                    // informe cuánto tardó la orden en aplicarse, y con el ritmo de
                    // 1 Hz la medida sería «hasta un segundo» siempre.
                    con.progreso_en_ms = 0;
                }
                r
            }
        };
        match efecto {
            Err(re) => {
                // Rechazo **semántico**: la sesión sigue viva. Contestarlo con
                // `protocolo` cerraría el canal por una orden mal escrita (D9).
                eprintln!("[canal] orden «{}» rechazada: {re}", orden.op);
                self.enviar(
                    id,
                    &Mensaje::Error(ErrorCtl {
                        code: CodigoError::control_rechazado,
                        mensaje: re.to_string(),
                        que_hacer: "mirar el estado de la emisión y repetir si corresponde".into(),
                        sesion_en_curso: None,
                    }),
                );
            }
            Ok(ef) => {
                // El corte de un `speed` o un `seek` tira el plan del receptor, pero
                // la cuenta del feed es acumulado de la emisión: hay que casarlas o
                // el `n` que viaja en `session_progress` sale desplazado lo que
                // llevara entregado hasta el corte. Se casa con `entregados_feed`,
                // el MISMO contador con el que luego se publica el progreso. Usar el
                // valor en directo del feed —más fresco— era peor: el progreso sigue
                // viajando con el sondeo de 1 Hz, y las dos series irían desfasadas
                // un segundo; el `n` publicado se caería a -1 hasta que el sondeo
                // alcanzara la base.
                if matches!(ef, EfectoControl::VaciarYEsperar) {
                    let llevados = self.entregados_feed.max(0) as usize;
                    let mut e = self.estado.borrow_mut();
                    if let Some(con) = e.conexiones.get_mut(&id) {
                        con.receptor.marcar_base_entregados(llevados);
                    }
                }
                // Bitácora del teléfono: es lo que lee el humano por SSH cuando la
                // pantalla no alcanza, y lo que el paso 9e del humo cuenta.
                eprintln!("[canal] reproduce «{}» aplicada", orden.op);
                let accion = match ef {
                    EfectoControl::PausarFeed => Some("pausar"),
                    EfectoControl::ReanudarFeed => Some("reanudar"),
                    // El plan viejo se tira y se espera el primer `n` del nuevo.
                    // `vaciar_pendientes` no invalida el fix: un cambio de ritmo no
                    // es una desconexión del GPS.
                    EfectoControl::VaciarYEsperar => Some("vaciar"),
                    // `stop`: no se toca la cola. Lo que ya entró es dato válido y
                    // va a reproducirse, como con `emision_fin{terminada}`.
                    EfectoControl::Parar => None,
                };
                if let Some(a) = accion {
                    self.control_reproduccion(QString::from(a));
                }
                self.refrescar_latido();
                self.estado_changed();
            }
        }
    }

    // ── Fichero por el canal `file` (3.2a) ────────────────────────────────

    /// ¿Esta conexión tiene una sesión autenticada? El Fichero sólo se acepta
    /// del diseñador que ya probó quién es (misma puerta que los ticks).
    ///
    /// La fuente de verdad es el ROL de esa conexión (`RolDispositivo::sesion`
    /// sale de su `Fase::Sesion`, que sólo se alcanza al verificar la firma del
    /// reto). `Estado::sesion_conexion` es un puntero **derivado** —dice quién
    /// sostiene la sesión global, para revocar y para las lecturas de la
    /// pantalla— y no se pregunta aquí a propósito: una sesión global viva
    /// puede estar reservada a un par caído (§5) mientras la conexión que
    /// acaba de entrar todavía no ha firmado nada, y aceptar «hay sesión» por
    /// eso sería dejar entrar Ficheros a quien no ha probado quién es.
    fn con_sesion(&self, id: u64) -> bool {
        con_sesion(&self.estado.borrow(), id)
    }

    /// El id de la sesión que **esta** conexión sostiene, si ha firmado ya.
    fn sesion_de(&self, id: u64) -> Option<String> {
        self.estado
            .borrow()
            .conexiones
            .get(&id)
            .and_then(|c| c.rol.sesion().map(|s| s.to_string()))
    }

    /// Error que **no** corta la sesión: una orden o una transferencia que no
    /// se puede atender no es un canal roto (`control_rechazado`).
    fn error_control(&mut self, id: u64, motivo: &str, detalle: &str, que_hacer: &str) {
        eprintln!("[canal] fichero: {motivo} — {detalle}");
        self.enviar(
            id,
            &Mensaje::Error(ErrorCtl {
                code: CodigoError::control_rechazado,
                mensaje: format!("{motivo}: {detalle}"),
                que_hacer: que_hacer.to_string(),
                sesion_en_curso: None,
            }),
        );
    }

    /// 3.2b: un Fichero acaba de aterrizar **por el cable**. Se apunta para
    /// poder contarle al diseñador la decisión que se tome (`panel_decision`) y
    /// se avisa a QML, que refresca la lista y —si el teléfono puede decidir
    /// (D7)— abre el panel. Aquí no se pregunta nada: nada arranca solo.
    fn anotar_recibido(&mut self, nombre: &str) {
        {
            let mut e = self.estado.borrow_mut();
            if !e.recibidos_por_red.iter().any(|n| n == nombre) {
                e.recibidos_por_red.push(nombre.to_string());
                // La pantalla no los enseña: la lista es el directorio. Con tope
                // para que un diseñador que reenvíe no deje crecer la memoria
                // de un objeto que vive toda la sesión.
                if e.recibidos_por_red.len() > 64 {
                    e.recibidos_por_red.remove(0);
                }
            }
        }
        self.fichero_recibido(QString::from(nombre.to_string()));
        self.estado_changed();
    }

    /// `file_push` (18): declarar el Fichero. La decisión de reanudar o no es
    /// del core (`sim_ficheros` + `fichero.rs`); aquí sólo se contesta el
    /// primer acuse y se guarda la transferencia en la conexión.
    fn on_file_push(&mut self, id: u64, push: FilePush) {
        if !self.con_sesion(id) {
            let ip = self.con_ip(id);
            self.rechazar(&ip, Motivo::Protocolo, Some("file_push sin sesión"));
            self.enviar(
                id,
                &Mensaje::Error(ErrorCtl {
                    code: CodigoError::protocolo,
                    mensaje: "file_push fuera de sesión".into(),
                    que_hacer: "abre sesión antes de enviar Ficheros".into(),
                    sesion_en_curso: None,
                }),
            );
            unsafe { navius_canal_cerrar(id) };
            return;
        }
        let ficha = Ficha {
            nombre: push.nombre.clone(),
            tam: push.tam,
            sha256: push.sha256.clone(),
            version_fichero: push.version_fichero.clone(),
        };
        let dir = sim_ficheros::directorio();
        // Un push nuevo manda: si el anterior no llegó a nada, no se queda
        // como transferencia abierta esperando trozos de otro fichero.
        if let Some(con) = self.estado.borrow_mut().conexiones.get_mut(&id) {
            con.fichero = None;
        }
        // Los nombres que **otras** conexiones están transfiriendo ahora mismo:
        // el `.parcial` es por nombre, así que dos conexiones con el mismo
        // nombre escribirían el mismo fichero. Esta conexión no cuenta (un push
        // nuevo suyo reemplaza al anterior, que es el caso de un reintento).
        let abiertas: Vec<String> = self
            .estado
            .borrow()
            .conexiones
            .iter()
            .filter(|(otro, _)| **otro != id)
            .filter_map(|(_, c)| c.fichero.as_ref().map(|t| t.nombre().to_string()))
            .collect();
        let respuesta = match Transferencia::empezar(&dir, &ficha, &abiertas) {
            Ok(Inicio::Transferir(t, desde)) => {
                let nombre = t.nombre().to_string();
                if let Some(con) = self.estado.borrow_mut().conexiones.get_mut(&id) {
                    // Un push nuevo reemplaza lo que hubiera: como mucho hay una
                    // transferencia por conexión y el `.parcial` anterior queda
                    // en disco para su propia reanudación.
                    con.fichero = Some(t);
                }
                eprintln!(
                    "[canal] fichero «{nombre}»: aceptando desde {desde} ({} B)",
                    ficha.tam
                );
                FileReady::aceptando(nombre, desde)
            }
            Ok(Inicio::YaEstaba { nombre, version }) => {
                eprintln!("[canal] fichero «{nombre}»: ya estaba idéntico ({version}); no se copia");
                self.anotar_recibido(&nombre);
                FileReady::listo(nombre, ficha.tam, sim_ficheros::aviso_de_version(&version))
            }
            Ok(Inicio::Completado { nombre, version, aviso_version }) => {
                eprintln!("[canal] fichero «{nombre}»: el .parcial estaba completo ({version})");
                self.anotar_recibido(&nombre);
                FileReady::listo(nombre, ficha.tam, aviso_version)
            }
            Err(r) => {
                eprintln!(
                    "[canal] fichero «{}» rechazado al empezar: {} ({})",
                    ficha.nombre, r.motivo, r.mensaje
                );
                FileReady::rechazado(ficha.nombre.clone(), r.motivo, r.que_hacer)
            }
        };
        self.enviar(id, &Mensaje::FileReady(respuesta));
    }

    /// `file_trozo` (19): mover bytes al `.parcial` en orden. El sha256 se
    /// comprueba al completar; el rename sólo ocurre tras verificarlo. Un
    /// trozo fuera de orden es `protocolo` **sin cerrar el canal**.
    fn on_file_trozo(&mut self, id: u64, trozo: FileTrozo) {
        if !self.con_sesion(id) {
            let ip = self.con_ip(id);
            self.rechazar(&ip, Motivo::Protocolo, Some("file_trozo sin sesión"));
            self.enviar(
                id,
                &Mensaje::Error(ErrorCtl {
                    code: CodigoError::protocolo,
                    mensaje: "file_trozo fuera de sesión".into(),
                    que_hacer: "abre sesión antes de enviar Ficheros".into(),
                    sesion_en_curso: None,
                }),
            );
            unsafe { navius_canal_cerrar(id) };
            return;
        }
        // Base64 roto: es de quien llama y se contesta el rechazo de la
        // transferencia, no un cierre.
        let datos = match trozo.bytes() {
            Ok(d) => d,
            Err(e) => {
                self.enviar(
                    id,
                    &Mensaje::FileReady(FileReady::rechazado(
                        trozo.nombre.clone(),
                        "protocolo",
                        "reenvía el Fichero; los datos del trozo no son base64",
                    )),
                );
                eprintln!("[canal] trozo ilegible: {e}");
                return;
            }
        };

        enum Accion {
            Nada,
            Listo {
                nombre: String,
                tam: u64,
                version: String,
                aviso_version: Option<String>,
            },
            Rechazo(rd_core::enlace::canal::RechazoFichero),
        }

        // ¿La conexión sigue en el mapa? Puede no estar: el C++ puede haber
        // avisado de su caída entre el cuadro y este trozo. Antes se salía en
        // silencio y el diseñador se quedaba esperando un acuse que ya no podía
        // llegar; ahora se deja rastro y se contesta lo que procede (nada por el
        // cable, porque no hay cable: el registro de rechazos y la bitácora).
        let mut sin_conexion = false;
        let (accion, quitar) = {
            let mut e = self.estado.borrow_mut();
            match e.conexiones.get_mut(&id) {
                None => {
                    sin_conexion = true;
                    (Accion::Nada, false)
                }
                Some(con) => match con.fichero.as_mut() {
                    None => (
                        Accion::Rechazo(rd_core::enlace::canal::RechazoFichero::nuevo(
                            "protocolo",
                            "no hay una transferencia abierta",
                            "empieza con file_push",
                        )),
                        false,
                    ),
                    Some(t) if t.nombre() != trozo.nombre => (
                        Accion::Rechazo(rd_core::enlace::canal::RechazoFichero::nuevo(
                            "protocolo",
                            format!(
                                "trozo para «{}» con la transferencia de «{}» abierta",
                                trozo.nombre,
                                t.nombre()
                            ),
                            "vuelve a enviar el Fichero",
                        )),
                        false,
                    ),
                    Some(t) => match t.aceptar(trozo.offset, &datos) {
                        Ok(Evento::Sigue { .. }) => (Accion::Nada, false),
                        Ok(Evento::Listo { nombre, version, aviso_version }) => {
                            let tam = t.ficha().tam;
                            (Accion::Listo { nombre, tam, version, aviso_version }, true)
                        }
                        Err(r) => {
                            // sha256/versión/contenido dejan la transferencia sin
                            // sentido (el parcial ya se borró) y un fallo de disco
                            // la deja sin fichero abierto. Un `protocolo` conserva
                            // el parcial y la transferencia para reanudar. El mapa
                            // es una función con prueba (`suelta_la_transferencia`):
                            // si el núcleo renombra un motivo, la prueba lo dice.
                            let quitar = suelta_la_transferencia(&r.motivo);
                            (Accion::Rechazo(r), quitar)
                        }
                    },
                },
            }
        };
        if sin_conexion {
            eprintln!(
                "[canal] file_trozo de «{}» (conexión {id}): la conexión ya no está, sin acuse que mandar",
                trozo.nombre
            );
            let ip = self.con_ip(id);
            self.rechazar(
                &ip,
                Motivo::Protocolo,
                Some("file_trozo de una conexión que ya no existe"),
            );
            return;
        }
        if quitar {
            if let Some(con) = self.estado.borrow_mut().conexiones.get_mut(&id) {
                con.fichero = None;
            }
        }
        match accion {
            Accion::Nada => {}
            Accion::Listo { nombre, tam, version, aviso_version } => {
                eprintln!(
                    "[canal] fichero «{nombre}» listo ({version}, {tam} B): entra en la lista"
                );
                self.enviar(
                    id,
                    &Mensaje::FileReady(FileReady::listo(nombre.clone(), tam, aviso_version)),
                );
                self.anotar_recibido(&nombre);
            }
            Accion::Rechazo(r) => {
                eprintln!(
                    "[canal] fichero «{}» rechazado: {} ({})",
                    trozo.nombre, r.motivo, r.mensaje
                );
                self.enviar(
                    id,
                    &Mensaje::FileReady(FileReady::rechazado(
                        trozo.nombre.clone(),
                        r.motivo,
                        r.que_hacer,
                    )),
                );
            }
        }
    }

    /// `session_start` (22): **el único sitio que inicia**. La 3.2a comprueba
    /// el modo, que el Fichero esté listado y que su hash coincida, y que la
    /// cola no la tenga ya el canal (exclusividad del productor). El arranque
    /// físico del Reproductor y la cola es de la 3.2b, por la señal
    /// `fichero_iniciado`; aquí no se toca el feed.
    fn on_session_start(&mut self, id: u64, arranque: SessionStart) {
        let suya = self.sesion_de(id);
        if let Some(razon) = motivo_de_sesion(suya.as_deref(), &arranque) {
            let detalle = match suya.as_deref() {
                Some(s) => format!(
                    "el arranque dice la sesión «{}» y esta conexión sostiene «{s}»",
                    arranque.sesion_id
                ),
                None => format!("«{}» sin sesión abierta en esta conexión", arranque.fichero),
            };
            let que_hacer = match razon {
                "sin_sesion" => "abre la sesión del canal antes de arrancar un Fichero",
                _ => "vuelve a pedir el arranque desde la sesión abierta",
            };
            self.error_control(id, razon, &detalle, que_hacer);
            return;
        }
        let dir = sim_ficheros::directorio();
        let cola_ocupada = {
            self.estado
                .borrow()
                .conexiones
                .values()
                .any(|c| c.receptor.activo())
        };
        if let Some((razon, que_hacer)) = motivo_de_arranque(&dir, &arranque, cola_ocupada) {
            self.error_control(id, razon, &arranque.fichero, que_hacer);
            return;
        }
        eprintln!(
            "[canal] session_start local: «{}» (sesión {})",
            arranque.fichero, arranque.sesion_id
        );
        // Nada arranca solo y aquí no se toca `SimGpsFeed`: se avisa del único
        // sitio que puede iniciar y la 3.2b hace el `abrir → cargar_ticks →
        // iniciar`, con la exclusividad que ya vive en `Main.qml`.
        {
            let mut e = self.estado.borrow_mut();
            if let Some(con) = e.conexiones.get_mut(&id) {
                con.sesion_local = true;
            }
        }
        self.fichero_iniciado(
            QString::from(arranque.fichero),
            QString::from(arranque.sesion_id),
        );
        self.estado_changed();
    }

    /// Un `session_progress` por segundo y conexión con emisión en marcha
    /// (contrato §4). Lo que el diseñador lee en pantalla sale de aquí, incluido
    /// el retardo y los huecos: el teléfono es el único que sabe qué llegó.
    fn progresar(&mut self) {
        let ahora = ahora_ms();
        // El contador de entregados es la propiedad que `Main.qml` enlaza desde
        // `SimGpsFeed.entregados` (D5). Se lee antes de prestar el estado.
        let entregados = self.entregados_feed.max(0) as usize;
        let avisos: Vec<(u64, ProgresoSesion)> = {
            let mut e = self.estado.borrow_mut();
            let mut fuera = Vec::new();
            for (id, con) in e.conexiones.iter_mut() {
                // Con la emisión en marcha, uno por segundo. Acabada, se siguen
                // mandando hasta ver el contador del feed parado: el pre-buffer
                // deja ~2 s de ticks por entregar y esa cifra también es del
                // diseñador (`ReceptorTicks::siguiente_informe`).
                if !con.receptor.informa_aun() {
                    continue;
                }
                if ahora.saturating_sub(con.progreso_en_ms) < PROGRESO_CADA_MS {
                    continue;
                }
                if !con.receptor.siguiente_informe(entregados as u64) {
                    continue;
                }
                con.progreso_en_ms = ahora;
                let p = con.receptor.progreso(
                    con.rol.sesion().unwrap_or(""),
                    entregados,
                    con.rol.reloj().desfase_medido(),
                );
                if con.receptor.en_cierre() {
                    // El texto que se va a quedar en el panel cuando el teléfono
                    // calle: que la última lectura no dependa de que alguien
                    // pregunte en el segundo exacto.
                    con.resumen_emision = Some(texto_emision("última emisión", &p));
                }
                fuera.push((*id, p));
            }
            fuera
        };
        for (id, p) in avisos {
            self.enviar(id, &Mensaje::ProgresoSesion(p));
        }
    }

    /// Se acabó la emisión de una conexión (corte, `session_end`, puerta
    /// apagada): se suelta el plan y se le dice a QML que **vacíe** la cola del
    /// feed con `cargar_ticks("[]")`. No se llama a `detener()`: el puerto
    /// conserva el último fix, como ante una pérdida real de señal (matriz de
    /// 2.5, «Corte a mitad»).
    fn parar_emision(&mut self, id: u64) {
        let habia = self.soltar_receptor(id);
        if habia {
            self.avisar_fin_emision(true);
        }
    }

    /// Fin anunciado por el diseñador (`emision_fin`, tipo 16). Dos finales que
    /// no se parecen: `terminada` deja la cola del feed reproducirse hasta el
    /// último tick; `cortada` la vacía, porque lo que venía después ya no
    /// existe. En los dos el receptor suelta el plan, que es lo que devuelve el
    /// temporizador de 10 ms a reposo y apaga el `session_progress` de 1 Hz.
    fn on_emision_fin(&mut self, id: u64, fin: EmisionFin) {
        // El id de sesión se coteja como con `session_end`: un aviso de otra
        // sesión (o repetido tras una reconexión) no puede parar una emisión que
        // no es suya ni vaciar la cola del feed.
        let (suya, en_curso) = {
            let e = self.estado.borrow();
            match e.conexiones.get(&id) {
                Some(con) => (con.rol.sesion().map(|x| x.to_string()), con.receptor.activo()),
                None => (None, false),
            }
        };
        let Some(suya) = suya else { return };
        if !fin.sesion_id.is_empty() && fin.sesion_id != suya {
            eprintln!(
                "[canal] emision_fin de otra sesión ({} ≠ {suya}): se ignora",
                fin.sesion_id
            );
            return;
        }
        if !en_curso {
            eprintln!("[canal] emision_fin sin emisión en curso (motivo {})", fin.motivo);
            return;
        }
        eprintln!(
            "[canal] emisión {}: {} ticks emitidos por el diseñador",
            fin.motivo, fin.emitidos
        );
        if fin.es_terminada() {
            // La cola del feed NO se toca: los ticks ya recibidos salen del
            // puerto uno a uno. El receptor entra en cierre y sigue informando
            // hasta que el contador pare, para que el diseñador vea la cifra
            // definitiva y no la de dos segundos antes.
            if let Some(con) = self.estado.borrow_mut().conexiones.get_mut(&id) {
                con.receptor.finalizar();
            }
            self.refrescar_latido();
            self.estado_changed();
            return;
        }
        self.soltar_receptor(id);
        self.avisar_fin_emision(true);
    }

    /// Para el receptor de una conexión y guarda la última lectura para el
    /// panel. Devuelve si había emisión que acabar.
    fn soltar_receptor(&mut self, id: u64) -> bool {
        let mut e = self.estado.borrow_mut();
        let Some(con) = e.conexiones.get_mut(&id) else {
            return false;
        };
        if !con.receptor.activo() {
            return false;
        }
        let entregados = self.entregados_feed.max(0) as usize;
        // (en cierre ya no es emisión en curso: un corte posterior no vacía lo
        // que entró antes del aviso de fin)
        let p = con.receptor.progreso(
            con.rol.sesion().unwrap_or(""),
            entregados,
            con.rol.reloj().desfase_medido(),
        );
        con.resumen_emision = Some(texto_emision("última emisión", &p));
        con.receptor.parar();
        true
    }

    /// El aviso a QML de que el plan se acabó (una sola forma, para que ningún
    /// camino se deje el `cargar_ticks("[]")` sin hacer). `cortada` vacía la
    /// cola del feed; `terminada` la deja reproducirse. Se llama ya con el
    /// receptor parado o con la conexión fuera del mapa.
    fn avisar_fin_emision(&mut self, cortada: bool) {
        if cortada {
            self.emision_cortada();
        } else {
            self.emision_terminada();
        }
        self.refrescar_latido();
        self.estado_changed();
    }

    /// El temporizador de 10 ms sólo despierta al cebo cuando hay eventos o
    /// alguien lo pide (`latido`). Con una emisión en marcha hace falta el
    /// latido: sin él, si el diseñador deja de mandar ticks, el teléfono no
    /// tendría ocasión de contar la pausa. El banco de carga lo necesita por lo
    /// mismo, así que la decisión es una sola.
    fn refrescar_latido(&mut self) {
        let hace_falta = {
            let e = self.estado.borrow();
            e.banco.is_some() || e.conexiones.values().any(|c| c.receptor.informa_aun())
        };
        unsafe { navius_canal_latido(if hace_falta { 1 } else { 0 }) };
    }

    /// Llama a la máquina de esta conexión. La conexión se sale del mapa
    /// mientras corre: el contexto que necesita (pares, sesión, ventana de
    /// PIN) vive en el mismo `Estado`, y dejarla dentro obligaría a prestar dos
    /// veces el mismo `RefCell`.
    fn tratar(&mut self, id: u64, entrada: Entrada) {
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
            self.estado.borrow().sesion.as_ref().map(|s| {
                format!("{}·{}{}", cortado(&s.sesion_id, 8), cortado(&s.huella, 12),
                        if s.reservada() { " (reservada)" } else { "" })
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
                ahora_ms: ahora_ms(),
                ventana_pin: &mut e.ventana_pin,
                sesion: &mut e.sesion,
            };
            let sal = con.rol.tratar(entrada, &mut ctx);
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
        // 2.5 (AD-19): la emisión muere con la sesión. Se apunta aquí y se
        // ejecuta al final, fuera de los préstamos de `Estado`.
        let mut cerrar_sesion = false;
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
                    cerrar_sesion = true;
                    pinte = true;
                }
                Suceso::Reconectado { huella, nombre } => {
                    println!("[canal] {nombre} reconectado por reto-firma ({huella})");
                }
                Suceso::Rechazo { motivo, detalle } => {
                    self.rechazar(ip, motivo, Some(&detalle));
                }
                Suceso::Aviso { texto } => println!("[canal] {texto}"),
                Suceso::SesionReanudada { sesion_id, huella } => {
                    // §5: el mismo par, la misma sesión (sin PIN).
                    self.guardar_pares();
                    println!("[canal] sesión {sesion_id} REANUDADA con {huella} (sin PIN)");
                    pinte = true;
                }
                Suceso::EsperaVencida { huella } => {
                    // La reserva de 30 s venció: la sesión queda libre.
                    println!("[canal] la reserva de la sesión de {huella} venció (30 s)");
                    {
                        let mut e = self.estado.borrow_mut();
                        e.sesion_conexion = None;
                    }
                    pinte = true;
                }
                Suceso::RelojMedido {
                    desfase_ms,
                    rtt_ms,
                    muestras,
                } => {
                    // AD-6: queda en la sesión (y la pantalla lo lee de aquí).
                    println!(
                        "[canal] reloj de sesión: offset {desfase_ms} ms · RTT {rtt_ms} ms ({muestras}/3)"
                    );
                    pinte = true;
                }
                Suceso::EnlaceReintentando { segundos, .. } => {
                    println!("[canal] el diseñador reintenta ({segundos} s de plazo)");
                }
                Suceso::EnlacePerdido { sesion_id } => {
                    println!("[canal] el diseñador perdió el enlace (sesión {sesion_id})");
                }
            }
        }
        if cerrar_sesion {
            self.parar_emision(id);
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
                ahora_ms: ahora_ms(),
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

/// La lista de Ficheros en el JSON que consume la 3.2b. Se construye a mano
/// (el móvil no lleva serde, 2.1) y con `escapa_json`, que es lo que impide
/// que un nombre con comillas rompa el documento entero.
fn lista_json(dir: &std::path::Path) -> String {
    let filas: Vec<String> = sim_ficheros::listar(dir)
        .iter()
        .map(|f| {
            format!(
                "{{\"nombre\":\"{}\",\"version\":\"{}\",\"fecha_ms\":{},\"tam\":{},\"sha256\":\"{}\"}}",
                escapa_json(&f.nombre),
                escapa_json(&f.version),
                f.fecha_ms,
                f.tam,
                escapa_json(&f.sha256)
            )
        })
        .collect();
    format!("[{}]", filas.join(","))
}

/// Qué impide que un `session_start` local arranque, en el orden en que se
/// comprueba. Es una función pura para poder probar la regla sin Qt: el
/// arranque exige `modo:"local"` (D1), el Fichero listado, su hash y la cola
/// libre (un solo productor; el canal emitiendo la ocupa).
fn motivo_para_no_arrancar(
    modo: &str,
    existe: bool,
    hash_ok: bool,
    cola_ocupada: bool,
) -> Option<(&'static str, &'static str)> {
    if modo != SessionStart::MODO_LOCAL {
        return Some((
            "modo_no_soportado",
            "el modo «stream» ya no arranca por aquí: usa el camino de la emisión",
        ));
    }
    if cola_ocupada {
        return Some((
            "cola_ocupada",
            "la cola la tiene el canal emitiendo; espera al final de la emisión",
        ));
    }
    if !existe {
        return Some((
            "fichero_no_encontrado",
            "vuelve a enviar el Fichero y espera el acuse «listo» antes de arrancarlo",
        ));
    }
    if !hash_ok {
        return Some((
            "hash",
            "el Fichero del dispositivo no es el que anuncia el arranque; vuelve a enviarlo",
        ));
    }
    None
}

/// La sesión, antes que el fichero: el arranque tiene que venir de una conexión
/// autenticada y decir **su** sesión. El id se coteja como con `emision_fin`:
/// un arranque de otra sesión (o repetido tras una reconexión) no puede mover
/// la cola de esta, y el `sesion_id` se propaga a QML en `fichero_iniciado`.
///
/// Está aparte para poder probarlo sin Qt: dentro del objeto, quitar la
/// comparación no rompía ninguna prueba.
fn motivo_de_sesion(suya: Option<&str>, arranque: &SessionStart) -> Option<&'static str> {
    let Some(suya) = suya else {
        return Some("sin_sesion");
    };
    if arranque.sesion_id != suya {
        return Some("sesion");
    }
    None
}

/// Las dos cosas que se pueden saber del Fichero que anuncia un arranque,
/// mirando el directorio del dispositivo: si está listado y si su contenido es
/// el que el arranque dice.
///
/// Es una función que sólo necesita el directorio y el `session_start` (como
/// `motivo_para_no_arrancar`, pero mirando el disco) para poder probarla sobre
/// un directorio temporal: antes esto vivía dentro del objeto Qt y las pruebas
/// pasaban booleanos literales, así que un `fichero_hash` vacío arrancaba el
/// fichero que hubiera con ese nombre sin que nada se quejara.
fn cotejar_fichero_del_arranque(dir: &std::path::Path, arranque: &SessionStart) -> (bool, bool) {
    let existe = sim_ficheros::ficha(dir, &arranque.fichero).is_some();
    if !existe {
        return (false, false);
    }
    // Sin sha256 no hay cotejo posible: el nombre solo no basta (el directorio
    // es la lista y puede haber un `nombre (2)`). Un hash vacío, corto o con
    // mayúsculas no se toma por bueno.
    if !fichero::sha256_valido(&arranque.fichero_hash) {
        return (true, false);
    }
    let hash_ok = sim_ficheros::sha256_de(dir, &arranque.fichero).as_deref()
        == Some(arranque.fichero_hash.as_str());
    (true, hash_ok)
}

/// La regla del arranque local, con el disco delante: es lo que llama
/// `on_session_start` y lo que se prueba con un directorio temporal.
fn motivo_de_arranque(
    dir: &std::path::Path,
    arranque: &SessionStart,
    cola_ocupada: bool,
) -> Option<(&'static str, &'static str)> {
    let (existe, hash_ok) = cotejar_fichero_del_arranque(dir, arranque);
    motivo_para_no_arrancar(&arranque.modo, existe, hash_ok, cola_ocupada)
}

/// La decisión del panel, del texto que manda QML al enum del contrato. Las
/// palabras de la pantalla («iniciar», «descartar», «ahora_no») viven aquí y
/// no en el núcleo: lo que viaja sigue siendo el token `snake_case` de
/// `DecisionPanel`, que es lo que fija el contrato.
fn decision_de_texto(t: &str) -> Option<DecisionPanel> {
    match t {
        "iniciar" => Some(DecisionPanel::Iniciar),
        "descartar" => Some(DecisionPanel::Descartar),
        "ahora_no" | "cerrar_sin_decidir" => Some(DecisionPanel::CerrarSinDecidir),
        _ => None,
    }
}

/// El nombre de la decisión para la bitácora del teléfono (lo que lee quien
/// depura sin GUI: la decisión no deja rastro en el cable de ida).
fn texto_decision(d: DecisionPanel) -> &'static str {
    match d {
        DecisionPanel::Iniciar => "iniciar",
        DecisionPanel::Descartar => "descartar",
        DecisionPanel::CerrarSinDecidir => "ahora_no",
    }
}

/// ¿Esta decisión se le cuenta al diseñador con `panel_decision`? Sólo las de un
/// Fichero que llegó **por el cable** en esta ejecución: lo que ya estaba en el
/// directorio no es noticia suya, y mandarlo sería inventar un origen.
fn decision_se_cuenta(recibidos_por_red: &[String], nombre: &str) -> bool {
    recibidos_por_red.iter().any(|n| n == nombre)
}

/// ¿Hay que soltar la transferencia de la conexión con este rechazo? Los que
/// dejan el `.parcial` sin sentido (o sin fichero abierto) sí; `protocolo` no,
/// porque conserva lo recibido para reanudar y el emisor puede seguir.
///
/// El mapa está aquí, con los tokens del núcleo (`fichero::motivo`) y no con
/// cadenas sueltas: renombrar uno en el núcleo y dejar esto mirando el viejo
/// dejaría la transferencia abierta en silencio, que es lo que nadie nota
/// hasta que el diseñador se queda esperando un acuse que no llega.
fn suelta_la_transferencia(razon: &str) -> bool {
    razon == fichero::motivo::SHA256
        || razon == sim_ficheros::MOTIVO_VERSION
        || razon == sim_ficheros::MOTIVO_CONTENIDO
        || razon == sim_ficheros::MOTIVO_DISCO
}

/// La puerta del Fichero, sobre el estado plano: sin Qt no hay objeto al que
/// preguntar, y esto es lo que hay que poder probar en el ordenador. Ver
/// `SimCanalQObj::con_sesion` para por qué se pregunta al rol de la conexión y
/// no a `Estado::sesion_conexion`.
fn con_sesion(e: &Estado, id: u64) -> bool {
    e.conexiones
        .get(&id)
        .map(|c| c.rol.sesion().is_some())
        .unwrap_or(false)
}

/// §5 en el teléfono: se cae una conexión y hay que decidir qué pasa con la
/// sesión global. Está separado del objeto Qt porque todo lo que toca es dato
/// plano (`Estado`, `Conexion` y la máquina de rd-core), y porque es la mitad
/// telefónica de la AC de reconexión: mientras vivió dentro del método, borrar
/// la llamada a `conexion_cerrada` no rompía ninguna prueba del ordenador y el
/// síntoma era sutil (el mismo par abría una sesión nueva en vez de reanudar).
///
/// Devuelve `true` si la sesión quedó reservada al par que se cayó.
fn caida_de_conexion(e: &mut Estado, id: u64, ahora: i64, ahora_ms: i64) -> bool {
    let Some(clave) = e.clave.clone() else {
        e.conexiones.remove(&id);
        return false;
    };
    let Some(mut con) = e.conexiones.remove(&id) else {
        // El C++ puede avisar de un socket que la escucha ya tiró por otro
        // camino. No hay rol al que preguntar, y la reserva de otro id es la
        // que está en vigor: no se toca.
        return false;
    };
    let mut ctx = CtxDispositivo {
        claves: &clave,
        pares: &mut e.pares,
        nombre: &e.nombre_dispositivo,
        version_navius: &e.version,
        ahora,
        ahora_ms,
        ventana_pin: &mut e.ventana_pin,
        sesion: &mut e.sesion,
    };
    // Quién decide la reserva es la máquina de rd-core, no este shim.
    con.rol.conexion_cerrada(&mut ctx);
    if e.sesion_conexion == Some(id) {
        e.sesion_conexion = None;
        e.sesion.as_ref().map(|s| s.reservada()).unwrap_or(false)
    } else {
        // Era una conexión sin sesión: no hay nada que reservar.
        false
    }
}

#[cfg(test)]
mod pruebas {
    use super::{
        caida_de_conexion, con_sesion, decision_de_texto, decision_se_cuenta, escapa_json,
        lista_json, motivo_de_arranque, motivo_de_sesion, motivo_para_no_arrancar,
        suelta_la_transferencia, texto_decision, texto_emision, Conexion, DecisionPanel, Estado,
        Masa, SessionStart,
    };
    use rd_core::enlace::canal::streaming::{ProgresoSesion, ReceptorTicks, RETARDO_SIN_MEDIR};
    use rd_core::enlace::canal::{
        AlmacenPares, ColaEmision, CtxDisenador, CtxDispositivo, Mensaje, ParClaves,
        RolDisenador, RolDispositivo, Salida, SesionGlobal,
    };

    /// Un instante cualquiera, en segundos y en ms (AD-6): las dos unidades van
    /// siempre juntas para que nadie las confunda dentro de la prueba.
    const AH: i64 = 1_700_000_000;
    const PIN: &str = "424242";

    fn conexion(ip: &str) -> Conexion {
        Conexion {
            ip: ip.to_string(),
            rol: RolDispositivo::nuevo(),
            buffer: Vec::new(),
            cola: ColaEmision::nueva(),
            receptor: ReceptorTicks::nuevo(),
                sesion_local: false,
            progreso_en_ms: 0,
            resumen_emision: None,
            masa: Masa::default(),
            fichero: None,
        }
    }

    /// Las cuentas de la masa se publican con las claves exactas que lee el banco
    /// de estados. No es un capricho de formato: el evaluador busca `recibidos`
    /// para saber si una tanda entró por el cable, y si mañana la clave cambia de
    /// nombre la prueba del teléfono falla sin decir por qué.
    #[test]
    fn las_cuentas_de_la_masa_se_publican_como_las_lee_el_banco() {
        let m = Masa { recibidos: 12, rechazados: 1, repudiados: 2, bytes: 345 };
        assert_eq!(
            m.json(),
            "{\"recibidos\":12,\"rechazados\":1,\"repudiados\":2,\"bytes\":345}"
        );
        // Sin medir no es lo mismo que cero, y en cero tienen que salir las cuatro
        // claves: un ack sin `masa={` es que el binario es anterior, no que no
        // llegara nada.
        assert_eq!(
            Masa::default().json(),
            "{\"recibidos\":0,\"rechazados\":0,\"repudiados\":0,\"bytes\":0}"
        );
    }

    /// La línea que lee el humano en el panel de Debug. Lo importante es el
    /// «sin medir»: un `0 ms` en esa pantalla se lee «el cable es instantáneo»
    /// y `-1` no significa eso, significa que las sondas de reloj todavía no
    /// dieron muestra (o no ha llegado ningún tick sellado).
    #[test]
    fn el_texto_de_la_emision_no_inventa_un_retardo() {
        let p = ProgresoSesion {
            sesion_id: "s".into(),
            n_entregado: 3,
            entregados: 4,
            retardo_emision_ms: RETARDO_SIN_MEDIR,
            reloj_offset_ms: 0,
            ticks_perdidos: vec![],
            perdidos_total: 0,
            en_pausa: false,
            factor_x100: 100,
        };
        let t = texto_emision("emisión en curso", &p);
        assert!(t.contains("sin medir"), "{t}");
        assert!(!t.contains("0 ms"), "un cero suelto se toma por una medición: {t}");
        assert!(t.contains("4 ticks entregados") && t.contains("sin huecos"), "{t}");
        // 2.6: el estado del reproduce, tal cual lo declaró el emisor. Con 1× no se
        // pinta ritmo (no es un dato, es el valor de fábrica), y `0` es «no lo dijo».
        let pausa = ProgresoSesion {
            en_pausa: true,
            factor_x100: 0,
            ..p.clone()
        };
        let t = texto_emision("última emisión", &pausa);
        assert!(t.contains("en pausa") && !t.contains("ritmo"), "{t}");
        let ritmo = ProgresoSesion { en_pausa: false, factor_x100: 150, ..p.clone() };
        assert!(texto_emision("emisión en curso", &ritmo).contains("ritmo 1,5×"));
        // Con retardo medido y huecos, el texto los dice los dos.
        let p2 = ProgresoSesion {
            retardo_emision_ms: 45,
            ticks_perdidos: vec![7, 8],
            perdidos_total: 2,
            ..p
        };
        let t2 = texto_emision("última emisión", &p2);
        assert!(t2.contains("retardo 45 ms") && t2.contains("2 ticks perdidos"), "{t2}");
    }

    /// El teléfono con una sesión en pie sostenida por la conexión 7.
    fn estado_con_sesion() -> Estado {
        let mut e = Estado::default();
        e.clave = Some(ParClaves::desde_semilla(b"prueba-de-canal-2-5-000000000000"));
        e.sesion = Some(SesionGlobal::nueva("sess-de-prueba", "a".repeat(64)));
        e.sesion_conexion = Some(7);
        e.conexiones.insert(7, conexion("127.0.0.1"));
        e
    }

    /// Una conexión que no era la de la sesión no puede tocarla: si esto se
    /// rompe, cualquier cliente que conecte y suelte tira la sesión de otro.
    #[test]
    fn la_caida_de_una_conexion_sin_sesion_no_la_toca() {
        let mut e = estado_con_sesion();
        e.conexiones.insert(9, conexion("192.168.1.50"));
        let reservada = caida_de_conexion(&mut e, 9, 1_000, 1_000_000);
        assert!(!reservada, "no era su sesión, no reserva nada");
        assert_eq!(e.sesion_conexion, Some(7), "la sesión sigue con su conexión");
        assert!(e.sesion.as_ref().map(|s| !s.reservada()).unwrap_or(false), "y sigue viva");
        assert!(!e.conexiones.contains_key(&9), "la conexión caída se borra");
    }

    /// Un aviso de un socket que ya no está en el mapa no debe borrar la
    /// reserva en vigor (el C++ puede llegar tarde tras un `cortar`).
    #[test]
    fn un_aviso_tarde_no_toca_la_reserva() {
        let mut e = estado_con_sesion();
        e.sesion.as_mut().expect("sesión").espera_hasta = Some(1_030);
        let reservada = caida_de_conexion(&mut e, 42, 1_000, 1_000_000);
        assert!(!reservada);
        assert!(e.sesion_conexion.is_some(), "la reserva sigue donde estaba");
        assert_eq!(e.sesion.as_ref().and_then(|s| s.espera_hasta), Some(1_030));
    }

    /// Cae la conexión dueña de la sesión: el shim se la queda reservado
    /// (`sesion_conexion` a `None`, `sesion` viva con `espera_hasta`). Que la
    /// reserva la fije rd-core está probado allí; lo que se prueba aquí es que
    /// el teléfono llama y limpia lo suyo.
    #[test]
    fn al_cerrar_la_conexion_duenia_el_shim_suelta_el_id() {
        let mut e = estado_con_sesion();
        // Sin saludo previo el rol está en `Inicio`, así que rd-core no reserva:
        // el shim no puede inventar la reserva, pero sí soltar el id.
        let reservada = caida_de_conexion(&mut e, 7, 1_000, 1_000_000);
        assert!(!reservada, "sin sesión en el rol no hay reserva que anunciar");
        assert_eq!(e.sesion_conexion, None, "la conexión que la sostenió ya no existe");
    }

    /// 3.2a: el arranque local exige `modo:"local"` (D1), un Fichero listado
    /// con su hash y la cola libre (un solo productor). Sin esas cuatro cosas
    /// no se emite `fichero_iniciado`, y el motivo se dice en español.
    #[test]
    fn el_arranque_local_exige_modo_fichero_hash_y_cola_libre() {
        assert_eq!(motivo_para_no_arrancar("local", true, true, false), None);
        let (m, _) = motivo_para_no_arrancar("stream", true, true, false).unwrap();
        assert_eq!(m, "modo_no_soportado", "stream no arranca por el camino local");
        let (m, _) = motivo_para_no_arrancar("local", true, true, true).unwrap();
        assert_eq!(m, "cola_ocupada", "el canal emitiendo ocupa la cola");
        let (m, _) = motivo_para_no_arrancar("local", false, true, false).unwrap();
        assert_eq!(m, "fichero_no_encontrado");
        let (m, _) = motivo_para_no_arrancar("local", true, false, false).unwrap();
        assert_eq!(m, "hash", "el nombre solo no basta: el directorio puede tener un (2)");
    }

    /// Lo de arriba con el disco delante: el `session_start` se coteja contra el
    /// directorio de verdad, no contra booleanos escritos a mano. Es lo que
    /// faltaba para que un `fichero_hash` vacío (o inventado) no arrancase el
    /// fichero que hubiera con ese nombre.
    #[test]
    fn el_arranque_local_se_coteja_contra_el_directorio() {
        use crate::sim_ficheros;
        use crate::sim_ficheros::pruebas::{dir_de_prueba, gpx};

        let d = dir_de_prueba("arranque");
        let contenido = gpx(Some("1.0"));
        std::fs::write(d.join("traza.gpx"), &contenido).unwrap();
        let sha = sim_ficheros::sha256_de(&d, "traza.gpx").expect("hash del listado");

        let arranque = |modo: &str, fichero: &str, hash: &str| SessionStart {
            sesion_id: "s".into(),
            modo: modo.into(),
            fichero: fichero.into(),
            fichero_hash: hash.into(),
            semilla: None,
            cadencia_hz: None,
            hora_inicio_utc: None,
            modelo_resumen: None,
        };

        // Lo bueno: listado y con su sha, no hay motivo.
        assert_eq!(
            motivo_de_arranque(&d, &arranque("local", "traza.gpx", &sha), false),
            None
        );
        // Sin hash no se arranca: antes `hash_ok` era `true` cuando el campo
        // venía vacío, y arrancaba lo que hubiera con ese nombre.
        for malo in ["", "ABC", &"A".repeat(64), &"0".repeat(64)] {
            let m = motivo_de_arranque(&d, &arranque("local", "traza.gpx", malo), false);
            assert_eq!(m.map(|(m, _)| m), Some("hash"), "hash «{malo}»");
        }
        // El que no está en el directorio no se arranca aunque el sha cuadre.
        let m = motivo_de_arranque(&d, &arranque("local", "otro.gpx", &sha), false);
        assert_eq!(m.map(|(m, _)| m), Some("fichero_no_encontrado"));
        // Un `.parcial` no es un Fichero listado.
        std::fs::write(d.join("a-medias.gpx.parcial"), &contenido).unwrap();
        let m = motivo_de_arranque(&d, &arranque("local", "a-medias.gpx.parcial", &sha), false);
        assert_eq!(m.map(|(m, _)| m), Some("fichero_no_encontrado"));
        // Y las otras dos reglas siguen donde estaban.
        let m = motivo_de_arranque(&d, &arranque("stream", "traza.gpx", &sha), false);
        assert_eq!(m.map(|(m, _)| m), Some("modo_no_soportado"));
        let m = motivo_de_arranque(&d, &arranque("local", "traza.gpx", &sha), true);
        assert_eq!(m.map(|(m, _)| m), Some("cola_ocupada"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// El arranque tiene que venir de la sesión que **esta** conexión sostiene:
    /// sin sesión no hay arranque, y el id de otra sesión (o el vacío que manda
    /// el diseñador con `unwrap_or("")` si no la tiene) se rechaza en vez de
    /// propagarse a QML.
    #[test]
    fn el_arranque_tiene_que_venir_de_la_sesion_de_su_conexion() {
        let arranque = |id: &str| SessionStart {
            sesion_id: id.into(),
            modo: SessionStart::MODO_LOCAL.into(),
            fichero: "traza.gpx".into(),
            fichero_hash: "a".repeat(64),
            semilla: None,
            cadencia_hz: None,
            hora_inicio_utc: None,
            modelo_resumen: None,
        };
        assert_eq!(motivo_de_sesion(Some("7d1a"), &arranque("7d1a")), None);
        assert_eq!(motivo_de_sesion(None, &arranque("7d1a")), Some("sin_sesion"));
        assert_eq!(motivo_de_sesion(Some("7d1a"), &arranque("")), Some("sesion"));
        assert_eq!(motivo_de_sesion(Some("7d1a"), &arranque("otra")), Some("sesion"));
    }

    /// El mapa que decide soltar la transferencia (`suelta_la_transferencia`),
    /// fijado motivo a motivo. Sin esto, renombrar un motivo en el núcleo dejaba
    /// la transferencia abierta para siempre y ninguna prueba se quejaba: el
    /// diseñador se queda esperando un acuse que no llega.
    #[test]
    fn la_transferencia_se_suelta_con_los_motivos_que_lo_piden() {
        use crate::sim_ficheros::pruebas::{dir_de_prueba, ficha_de, gpx};
        use crate::sim_ficheros::{
            Evento, Inicio, Transferencia, MOTIVO_ABIERTA, MOTIVO_CONTENIDO, MOTIVO_DISCO,
            MOTIVO_VERSION,
        };
        use rd_core::enlace::canal::fichero::motivo;

        // Los que dejan el `.parcial` sin sentido o la transferencia sin fichero
        // abierto: se suelta.
        for m in [
            motivo::SHA256,
            MOTIVO_VERSION,
            MOTIVO_CONTENIDO,
            MOTIVO_DISCO,
        ] {
            assert!(suelta_la_transferencia(m), "«{m}» tiene que soltar");
        }
        // Los que conservan la transferencia (para reanudar) o que ni llegan a
        // abrirla: no se suelta nada.
        for m in [
            motivo::PROTOCOLO,
            motivo::NOMBRE,
            motivo::TAM,
            motivo::RUTA,
            MOTIVO_ABIERTA,
        ] {
            assert!(!suelta_la_transferencia(m), "«{m}» no debe soltar");
        }

        // Y no es teoría: los motivos que producen las transferencias de verdad
        // caen donde dice el mapa.
        let d = dir_de_prueba("suelta");
        let contenido = gpx(Some("1.0"));

        // sha256 que no cuadra → se suelta.
        let mut f = ficha_de("traza.gpx", &contenido);
        f.sha256 = "0".repeat(64);
        let mut t = match Transferencia::empezar(&d, &f, &[]).unwrap() {
            Inicio::Transferir(t, _) => t,
            otro => panic!("{otro:?}"),
        };
        let e = t.aceptar(0, contenido.as_bytes()).unwrap_err();
        assert!(suelta_la_transferencia(&e.motivo), "{}", e.motivo);

        // trozo fuera de orden → se conserva para reanudar.
        let f = ficha_de("otra.gpx", &contenido);
        let mut t = match Transferencia::empezar(&d, &f, &[]).unwrap() {
            Inicio::Transferir(t, _) => t,
            otro => panic!("{otro:?}"),
        };
        t.aceptar(0, &contenido.as_bytes()[..10]).unwrap();
        let e = t.aceptar(999, b"x").unwrap_err();
        assert!(!suelta_la_transferencia(&e.motivo), "{}", e.motivo);

        // sin versión → se suelta (`version`).
        let sin_version = gpx(None);
        let f = ficha_de("sin.gpx", &sin_version);
        let mut t = match Transferencia::empezar(&d, &f, &[]).unwrap() {
            Inicio::Transferir(t, _) => t,
            otro => panic!("{otro:?}"),
        };
        match t.aceptar(0, sin_version.as_bytes()) {
            Err(e) => assert!(suelta_la_transferencia(&e.motivo), "{}", e.motivo),
            Ok(Evento::Listo { .. }) => panic!("sin versión no se lista"),
            Ok(otro) => panic!("{otro:?}"),
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 3.2b: las tres palabras del panel son las del contrato, y sólo ésas. La
    /// traducción vive aquí porque el texto es de la pantalla; lo que viaja es
    /// el token de `DecisionPanel`.
    #[test]
    fn las_tres_decisiones_del_panel_se_traducen_al_contrato() {
        assert_eq!(decision_de_texto("iniciar"), Some(DecisionPanel::Iniciar));
        assert_eq!(decision_de_texto("descartar"), Some(DecisionPanel::Descartar));
        assert_eq!(decision_de_texto("ahora_no"), Some(DecisionPanel::CerrarSinDecidir));
        // El token del contrato también vale: el arnés del cable lo usa tal cual.
        assert_eq!(
            decision_de_texto("cerrar_sin_decidir"),
            Some(DecisionPanel::CerrarSinDecidir)
        );
        for basura in ["", "Iniciar", "cerrar", "iniciar "] {
            assert!(decision_de_texto(basura).is_none(), "«{basura}» no es una decisión");
        }
        // Y el nombre para la bitácora es el de la pantalla, no el enum.
        assert_eq!(texto_decision(DecisionPanel::Iniciar), "iniciar");
        assert_eq!(texto_decision(DecisionPanel::Descartar), "descartar");
        assert_eq!(texto_decision(DecisionPanel::CerrarSinDecidir), "ahora_no");
    }

    /// 3.2b: sólo se le cuenta al diseñador lo que llegó por el cable. Un
    /// Fichero que ya estaba en el directorio no es noticia suya, y mandar su
    /// decisión sería inventar un origen que no tuvo.
    #[test]
    fn solo_se_cuenta_lo_que_llego_por_el_cable() {
        let recibidos = vec!["de-red.gpx".to_string()];
        assert!(decision_se_cuenta(&recibidos, "de-red.gpx"));
        assert!(!decision_se_cuenta(&recibidos, "de-antes.gpx"));
        assert!(!decision_se_cuenta(&[], "de-red.gpx"));
    }

    /// 3.2a: la lista se publica como JSON válido con las claves que consume
    /// la 3.2b (nombre, versión, fecha, tamaño y sha). Aunque el directorio
    /// esté vacío, es un array y no un objeto roto.
    #[test]
    fn la_lista_de_ficheros_es_un_json_valido() {
        let dir = std::env::temp_dir().join(format!("navius-lista-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(lista_json(&dir), "[]", "vacía es []");
        // Un nombre con comillas (imposible por `nombre_valido`, pero el JSON
        // se monta a mano) no puede romper el documento: `escapa_json` lo deja
        // como `\\\"` dentro de la cadena y el número de comillas sin escapar
        // no cambia.
        std::fs::write(dir.join("raro\"o.gpx"), b"x").unwrap();
        let lleno = lista_json(&dir);
        assert!(lleno.starts_with("[{\"nombre\":\""), "{lleno}");
        assert!(lleno.contains(r#"raro\"o.gpx"#), "{lleno}");
        assert!(lleno.contains("\"fecha_ms\":") && lleno.contains("\"tam\":"));
        // Cinco pares de comillas estructurales por fila + las claves: basta
        // con que no quede ninguna comilla suelta dentro del valor.
        assert!(lleno.ends_with("}]"), "{lleno}");
        let _ = std::fs::remove_dir_all(&dir);
    }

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

    // ─── 3.2a: la puerta del Fichero, con sesiones de verdad ───────────────

    /// Lo mismo que hace el shim en `tratar`: la conexión se sale del mapa
    /// mientras corre la máquina (el contexto presta el resto del estado), y al
    /// volver se apunta quién sostiene la sesión global. Repetirlo aquí es a
    /// propósito: lo que se prueba es justo esa contabilidad.
    fn tratar(e: &mut Estado, id: u64, m: Mensaje, ahora: i64) -> Salida {
        let mut con = e.conexiones.remove(&id).expect("la conexión existe");
        let sal = {
            let mut dx = CtxDispositivo {
                claves: e.clave.as_ref().expect("clave del dispositivo"),
                pares: &mut e.pares,
                nombre: &e.nombre_dispositivo,
                version_navius: &e.version,
                ahora,
                ahora_ms: ahora * 1000,
                ventana_pin: &mut e.ventana_pin,
                sesion: &mut e.sesion,
            };
            con.rol.tratar(m.into(), &mut dx)
        };
        if con.rol.sesion().is_some() {
            e.sesion_conexion = Some(id);
        }
        e.conexiones.insert(id, con);
        sal
    }

    /// Lo mismo que hace el diseñador con lo que le contesta el teléfono: cada
    /// mensaje entra en su máquina y lo que sale se acumula para el cable.
    /// Devuelve los mensajes EN ORDEN, que es lo que después se le da al
    /// teléfono — igual que en el cable.
    fn paso_disenador(
        rz: &mut RolDisenador,
        cz: &ParClaves,
        pz: &mut AlmacenPares,
        mensajes: &[Mensaje],
        ahora: i64,
    ) -> Vec<Mensaje> {
        let mut salida = Vec::new();
        for m in mensajes {
            let mut zx = CtxDisenador {
                claves: cz,
                pares: pz,
                nombre: "despacho",
                version: "0.1",
                ahora,
                ahora_ms: ahora * 1000,
            };
            salida.extend(rz.tratar(m.clone().into(), &mut zx).mensajes);
        }
        salida
    }

    /// El saludo del diseñador, con su huella (D14.4), que es lo único que hace
    /// falta para que el teléfono le ofrezca reanudar sin PIN.
    fn saludo(rz: &RolDisenador, cz: &ParClaves, pz: &mut AlmacenPares, ahora: i64) -> Mensaje {
        let zx = CtxDisenador {
            claves: cz,
            pares: pz,
            nombre: "despacho",
            version: "0.1",
            ahora,
            ahora_ms: ahora * 1000,
        };
        Mensaje::Hello(rz.hello(&zx))
    }

    /// El `auth_responde` que el diseñador saca de los mensajes del teléfono.
    fn firmar_reto(rz: &mut RolDisenador, cz: &ParClaves, pz: &mut AlmacenPares, reto: &[Mensaje], ahora: i64) -> Mensaje {
        paso_disenador(rz, cz, pz, reto, ahora)
            .into_iter()
            .find(|m| matches!(m, Mensaje::AuthResponde(_)))
            .expect("el diseñador firma el reto que le mandaron")
    }

    /// **El escenario del 26/11, con sesiones de verdad.** La puerta del Fichero
    /// (`con_sesion`) pregunta por el rol de la conexión, y el teléfono abre
    /// sesión por los dos caminos que usa el diseñador: emparejando con PIN y
    /// reanudando por reto-firma sin PIN (§5). Lo que esta prueba fija:
    ///
    ///  - después de firmar, el `file_push` entra (la puerta abierta);
    ///  - antes de firmar, no — y la sesión global que el teléfono guarda no es
    ///    excusa: en la reanudación está viva (reservada al par que se cayó) y
    ///    la conexión nueva sigue cerrada hasta que firma;
    ///  - y una tercera conexión que sólo saluda no hereda la puerta abierta.
    ///
    /// El humo del 26/11 salió rojo por el orden de escritura del arnés (el
    /// ejemplo mandaba el `file_push` antes que su propio `auth_responde`), no
    /// porque la puerta preguntara a quien no debía: los dos criterios que hay
    /// en el teléfono —`conexiones[id].rol.sesion()`, que es la verdad, y
    /// `Estado::sesion_conexion`, que es el puntero derivado— coinciden, y aquí
    /// se exige que sigan coincidiendo.
    #[test]
    fn el_fichero_entra_por_la_conexion_que_ya_firmo_y_por_ninguna_otra() {
        let mut e = Estado::default();
        e.clave = Some(ParClaves::desde_semilla(b"prueba-3-2a-clave-tfno-000000000"));
        e.nombre_dispositivo = "epo2".to_string();
        e.version = "1.0.17".to_string();
        // La ventana de emparejamiento abierta, como cuando el humano lee el PIN.
        e.ventana_pin = Some((PIN.to_string(), AH + 60));
        e.conexiones.insert(1, conexion("127.0.0.1"));

        let cz = ParClaves::desde_semilla(b"prueba-3-2a-clave-pc---000000000");
        let mut pz = AlmacenPares::default();
        let mut rz = RolDisenador::nuevo();

        // ── 1. Emparejar con PIN y abrir sesión ───────────────────────────
        tratar(&mut e, 1, saludo(&rz, &cz, &mut pz, AH), AH);
        let zx = CtxDisenador {
            claves: &cz,
            pares: &mut pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
            ahora_ms: AH * 1000,
        };
        let pair_begin = Mensaje::PairBegin(rz.pair_begin(&zx, PIN));
        drop(zx);
        let sal = tratar(&mut e, 1, pair_begin, AH);
        assert!(
            sal.mensajes.iter().any(|m| matches!(m, Mensaje::PairOk(_))),
            "con el PIN bueno el teléfono empareja: {:?}",
            sal.mensajes
        );
        let firma = firmar_reto(&mut rz, &cz, &mut pz, &sal.mensajes, AH);
        // El `file_push` del 26/11 llegaba en este punto, con el reto fuera y la
        // firma aún sin llegar. No hay sesión: exactamente lo que el teléfono
        // contestaba.
        assert!(
            !con_sesion(&e, 1),
            "con el reto fuera y sin firmar no hay sesión para el Fichero"
        );
        assert_eq!(e.sesion_conexion, None, "y nadie sostiene la sesión global");
        tratar(&mut e, 1, firma, AH);
        assert!(con_sesion(&e, 1), "firmado el reto, la puerta está abierta");
        assert_eq!(e.sesion_conexion, Some(1), "y el puntero apunta a esa conexión");
        let sesion = e.sesion.as_ref().expect("sesión abierta").sesion_id.clone();

        // ── 2. El diseñador se cae y vuelve por reto-firma, sin PIN (§5) ──
        assert!(
            caida_de_conexion(&mut e, 1, AH, AH * 1000),
            "la sesión queda reservada al par que se cayó"
        );
        assert_eq!(e.sesion_conexion, None, "ya no hay conexión que la sostenga");
        assert!(
            e.sesion.as_ref().map(|s| s.reservada()).unwrap_or(false),
            "pero la sesión sigue viva, esperando"
        );
        e.conexiones.insert(2, conexion("127.0.0.1"));
        let sal = tratar(&mut e, 2, saludo(&rz, &cz, &mut pz, AH + 9), AH + 9);
        let firma = firmar_reto(&mut rz, &cz, &mut pz, &sal.mensajes, AH + 9);
        // La sesión global está VIVA en este instante: si la puerta preguntara
        // «¿hay sesión?» en vez de «¿esta conexión ha firmado?», el Fichero
        // entraría sin autenticar. Por eso esta aserción va aquí.
        assert!(e.sesion.is_some(), "la sesión global está viva (reservada)");
        assert!(
            !con_sesion(&e, 2),
            "pero la conexión nueva no ha firmado: el Fichero no entra"
        );
        tratar(&mut e, 2, firma, AH + 9);
        assert!(con_sesion(&e, 2), "firmado el reto, la puerta está abierta");
        assert_eq!(e.sesion_conexion, Some(2), "el puntero se muda a la conexión nueva");
        assert_eq!(
            e.sesion.as_ref().map(|s| s.sesion_id.clone()),
            Some(sesion),
            "y es la MISMA sesión (reanudada), no una nueva"
        );

        // ── 3. Otra conexión que sólo saluda no hereda nada ───────────────
        e.conexiones.insert(3, conexion("192.168.1.50"));
        tratar(&mut e, 3, saludo(&rz, &cz, &mut pz, AH + 10), AH + 10);
        assert!(
            !con_sesion(&e, 3),
            "el saludo no abre la puerta del Fichero: sólo la firma del reto"
        );
        assert!(con_sesion(&e, 2), "y la sesión sigue donde estaba");
        assert_eq!(e.sesion_conexion, Some(2));
    }
}
