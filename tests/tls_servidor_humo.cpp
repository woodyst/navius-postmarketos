// Humo del servidor TLS del canal (2.3) sin teléfono: dos formas de aceptar la
// conexión, la mala primero.
//
//   g++ -fPIC tests/tls_servidor_humo.cpp $(pkg-config --cflags --libs Qt5Network) -o /tmp/tls_servidor
//   /tmp/tls_servidor --malo  /tmp/navius-tls.crt /tmp/navius-tls.key 47999
//   /tmp/tls_servidor --bueno /tmp/navius-tls.crt /tmp/navius-tls.key 47999
//   openssl s_client -connect 127.0.0.1:47999 -brief </dev/null      # (en otra terminal)
//
// Por qué existe: el 20/11 el canal escuchaba, el TCP se establecía, y aun así
// no contestábamos al ClientHello — ni alert TLS, ni cierre, nada. La bitácora
// del teléfono lo delató: `QSocketNotifier: Invalid socket 71 and type 'Read',
// disabling...`. Aceptábamos con `QTcpServer::newConnection` +
// `nextPendingConnection()`, y después pasábamos el descriptor a un `QSslSocket`
// nuevo: el `QTcpSocket` intermedio tiene su propio QSocketNotifier sobre el
// mismo descriptor, y cuando ese objeto muere cierra el descriptor que el
// QSslSocket ya creía suyo. El resultado es exactamente el observado: conexión
// establecida,fd inválido para Qt, y silencio hasta el timeout del cliente.
//
// `--bueno` es la forma correcta: `QTcpServer::incomingConnection()` recibe el
// descriptor crudo y no crea nunca el QTcpSocket intermedio.
#include <QtCore/QCoreApplication>
#include <QtCore/QFile>
#include <QtCore/QThread>
#include <QtNetwork/QAbstractSocket>
#include <QtNetwork/QSslCipher>
#include <QtNetwork/QSslConfiguration>
#include <QtNetwork/QSslKey>
#include <QtNetwork/QSslSocket>
#include <QtNetwork/QTcpServer>

#include <cstdio>
#include <cstdlib>
#include <cstring>

static QSslConfiguration config_desde(const char *crt, const char *key, bool &ok) {
    ok = false;
    QFile f(crt);
    if (!f.open(QIODevice::ReadOnly)) { printf("no puedo leer %s\n", crt); return {}; }
    const QByteArray cert_pem = f.readAll();
    f.close();
    f.setFileName(key);
    if (!f.open(QIODevice::ReadOnly)) { printf("no puedo leer %s\n", key); return {}; }
    const QByteArray clave_pem = f.readAll();
    f.close();

    const QByteArray compilado_con = QSslSocket::sslLibraryBuildVersionString().toUtf8();
    const QByteArray cargado = QSslSocket::sslLibraryVersionString().toUtf8();
    printf("SSL soportado: %d  (compilado con %s / cargado %s)\n",
           QSslSocket::supportsSsl(), compilado_con.constData(), cargado.constData());

    auto cs = QSslCertificate::fromData(cert_pem, QSsl::Pem);
    QSslKey k(clave_pem, QSsl::Ec, QSsl::Pem, QSsl::PrivateKey);
    printf("certificados: %d  clave nula: %d\n", (int)cs.size(), k.isNull() ? 1 : 0);
    if (cs.isEmpty() || k.isNull()) return {};

    QSslConfiguration cfg = QSslConfiguration::defaultConfiguration();
    cfg.setLocalCertificate(cs.first());
    cfg.setPrivateKey(k);
    cfg.setPeerVerifyMode(QSslSocket::VerifyNone);
    cfg.setProtocol(QSsl::TlsV1_2OrLater);
    ok = true;
    return cfg;
}

static void vigilar(QSslSocket *s, qint64 id, bool *terminada) {
    QObject::connect(s, &QSslSocket::encrypted, [s, id, terminada]() {
        // Qt 5.15 y Qt 6 nombran distinto el mismo dato.
#if QT_VERSION >= QT_VERSION_CHECK(6, 0, 0)
        const QString protocolo = s->sessionProtocol().name();
        const QString cifrado = s->sessionCipher().name();
#else
        const QString protocolo = QString::number((int)s->sessionProtocol());
        const QString cifrado = s->sessionCipher().name();
#endif
        printf("  [%lld] HANDSHAKE OK  protocolo=%s  cifrado=%s\n", id,
               protocolo.toUtf8().constData(), cifrado.toUtf8().constData());
        *terminada = true;
    });
    QObject::connect(s, &QAbstractSocket::errorOccurred, [s, id](QAbstractSocket::SocketError) {
        printf("  [%lld] ERROR %s\n", id, s->errorString().toUtf8().constData());
    });
    QObject::connect(s, &QAbstractSocket::disconnected, [s, id]() {
        printf("  [%lld] desconectada\n", id);
        s->deleteLater();
    });
    s->startServerEncryption();
}

// ── forma buena: incomingConnection, sin QTcpSocket intermedio ──────────────
class ServidorBueno : public QTcpServer {
public:
    QSslConfiguration cfg;
    bool *terminada = nullptr;
    qint64 siguiente = 1;
    void incomingConnection(qintptr descriptor) override {
        QSslSocket *s = new QSslSocket();
        if (!s->setSocketDescriptor(descriptor)) {
            printf("  setSocketDescriptor falló\n");
            delete s;
            return;
        }
        s->setSslConfiguration(cfg);
        printf("  [%lld] conexión aceptada (descriptor %lld)\n", siguiente, (long long)descriptor);
        vigilar(s, siguiente++, terminada);
    }
};

int main(int argc, char **argv) {
    int i = 1;
    bool bueno = true;
    if (i < argc && strcmp(argv[i], "--malo") == 0) { bueno = false; i++; }
    else if (i < argc && strcmp(argv[i], "--bueno") == 0) { bueno = true; i++; }
    const char *crt = i < argc ? argv[i++] : "/tmp/navius-tls.crt";
    const char *key = i < argc ? argv[i++] : "/tmp/navius-tls.key";
    int puerto = i < argc ? atoi(argv[i]) : 47999;

    bool ok = false;
    QSslConfiguration cfg = config_desde(crt, key, ok);
    if (!ok) { printf("HUMO TLS: FALLA (config)\n"); return 1; }

    QCoreApplication app(argc, argv);
    bool terminada = false;

    if (bueno) {
        ServidorBueno serv;
        serv.cfg = cfg;
        serv.terminada = &terminada;
        if (!serv.listen(QHostAddress::LocalHost, (quint16)puerto)) {
            printf("HUMO TLS: FALLA (listen: %s)\n", serv.errorString().toUtf8().constData());
            return 1;
        }
        printf("escuchando en %d (incomingConnection)\n", puerto);
        for (int n = 0; n < 400 && !terminada; ++n) {
            QCoreApplication::processEvents();
            QThread::msleep(25);
        }
        printf("HUMO TLS: %s\n", terminada ? "OK" : "SIN HANDSHAKE");
        return terminada ? 0 : 1;
    }

    // Forma mala, tal cual estaba en el shim el 20/11.
    QTcpServer serv;
    QObject::connect(&serv, &QTcpServer::newConnection, [&serv, &cfg, &terminada]() {
        QTcpSocket *tcp = serv.nextPendingConnection();
        QSslSocket *s = new QSslSocket();
        if (!s->setSocketDescriptor(tcp->socketDescriptor())) {
            tcp->abort(); delete tcp; return;
        }
        tcp->setParent(s);          // ← el intermedio vive con la TLS
        s->setSslConfiguration(cfg);
        printf("  conexión aceptada (vía nextPendingConnection)\n");
        vigilar(s, 1, &terminada);
    });
    if (!serv.listen(QHostAddress::LocalHost, (quint16)puerto)) {
        printf("HUMO TLS: FALLA (listen: %s)\n", serv.errorString().toUtf8().constData());
        return 1;
    }
    printf("escuchando en %d (newConnection + nextPendingConnection)\n", puerto);
    for (int n = 0; n < 400 && !terminada; ++n) {
        QCoreApplication::processEvents();
        QThread::msleep(25);
    }
    printf("HUMO TLS: %s\n", terminada ? "OK" : "SIN HANDSHAKE");
    return terminada ? 0 : 1;
}
