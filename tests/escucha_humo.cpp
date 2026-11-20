// Humo del trozo Qt del canal (2.3), sin Navius: reproduce lo que hace
// `navius_canal_escucha` — QSslKey ed25519 (QSsl::Opaque, Qt 5.15 no lo nombra),
// QSslConfiguration y QTcpServer::listen. Si esto revienta en el host, el fallo
// es de Qt/OpenSSL y no de nuestro estado; si pasa, el sospechoso es el Rust.
//
//   g++ -fPIC tests/escucha_humo.cpp $(pkg-config --cflags --libs Qt5Network Qt5Core) -o /tmp/escucha_humo
//   /tmp/escucha_humo /tmp/der/c2.pem /tmp/der/k2.pem 47654
#include <QTcpServer>
#include <QSslConfiguration>
#include <QSslKey>
#include <QSslCertificate>
#include <QSslSocket>
#include <QCoreApplication>
#include <QFile>
#include <QTextStream>
#include <cstdio>

static QByteArray leer(const char *ruta) {
    QFile f(QString::fromUtf8(ruta));
    if (!f.open(QIODevice::ReadOnly)) { fprintf(stderr, "no se pudo leer %s\n", ruta); exit(2); }
    return f.readAll();
}

int main(int argc, char **argv) {
    QCoreApplication app(argc, argv);
    const char *crt = argc > 1 ? argv[1] : "/tmp/navius_tls.crt";
    const char *key = argc > 2 ? argv[2] : "/tmp/navius_tls.key";
    ushort puerto   = argc > 3 ? (ushort)QString(argv[3]).toUInt() : 47654;

    auto certs = QSslCertificate::fromData(leer(crt), QSsl::Pem);
    printf("certificados: %d  (nul? %d)\n", (int)certs.size(), certs.isEmpty() ? 1 : 0);
    if (!certs.isEmpty()) printf("  asunto: %s\n", certs.first().subjectDisplayName().toUtf8().constData());

    // Se prueban las dos formas de pedir la clave privada: la que Qt sabe
    // nombrar (Ec) y la que se deja adivinar a OpenSSL (Opaque).
    QSslKey k(leer(key), QSsl::Ec, QSsl::Pem, QSsl::PrivateKey);
    QSslKey o(leer(key), QSsl::Opaque, QSsl::Pem, QSsl::PrivateKey);
    printf("clave Ec: isNull=%d tipo=%d   Opaque: isNull=%d tipo=%d\n",
           k.isNull() ? 1 : 0, (int)k.algorithm(), o.isNull() ? 1 : 0, (int)o.algorithm());
    if (k.isNull()) k = o;

    QSslConfiguration cfg = QSslConfiguration::defaultConfiguration();
    printf("config por defecto obtenida\n");
    if (certs.isEmpty()) {
        printf("EL PEM DEL CERTIFICADO NO ES LEGIBLE (no llega a la config TLS)\n");
        return 1;
    }
    cfg.setLocalCertificate(certs.first());
    cfg.setPrivateKey(k);
    cfg.setPeerVerifyMode(QSslSocket::VerifyNone);
    cfg.setProtocol(QSsl::TlsV1_2OrLater);
    printf("config preparada\n");

    // Igual que en el shim: QTcpServer no sabe de TLS en Qt5; lo que se prueba
    // aquí es si el QSslConfiguration con clave ed25519 se traga sin morir.
    QSslSocket s1;
    s1.setSslConfiguration(cfg);
    printf("QSslSocket con esa config: ok\n");
    QTcpServer serv;
    bool ok = serv.listen(QHostAddress::Any, puerto);
    printf("listen(%u): %d  error=%s\n", puerto, ok ? 1 : 0, serv.errorString().toUtf8().constData());

    // Y una mano TLS de verdad, para ver si el problema aparece al negociar.
    QTcpServer sin;
    if (sin.listen(QHostAddress::LocalHost, puerto + 1)) {
        printf("servidor de control en %u\n", puerto + 1);
    }
    printf("FIN DEL HUMO QT\n");
    return 0;
}
