// Humo del certificado del canal (2.3, D14.1) sin teléfono: exactamente el
// mismo OpenSSL C API + Qt que `navius_canal_certificado_ec`, y escribe los PEM
// para que `escucha_humo` compruebe después si Qt 5.15 los carga de verdad.
//
//   g++ -fPIC tests/cert_ec_humo.cpp $(pkg-config --cflags --libs Qt5Core openssl) -o /tmp/cert_ec_humo
//   /tmp/cert_ec_humo /tmp/navius_tls.crt /tmp/navius_tls.key        empaquetado actual
//   /tmp/cert_ec_humo --bio /tmp/navius_tls.crt /tmp/navius_tls.key  empaquetado con BIO_s_mem
//
// Los dos empaquetados importan porque el segundo fue el que reventó en el
// teléfono (`--bio`): con `BIO_s_mem` + `BIO_ctrl(BIO_CTRL_INFO)` y
// `BIO_reset` de por medio, el `bm->data` que se le pasaba a QByteArray había
// dejado de ser memoria válida y el `memcpy` de Qt copiaba desde texto del
// propio PEM. En glibc se ve como «stack smashing detected»; en musl, como
// SIGSEGV. `--bio` está aquí para que eso se pueda reproducir en una máquina,
// no en un ciclo de empaquetado de cuatro minutos.
#include <openssl/ec.h>
#include <openssl/err.h>
#include <openssl/evp.h>
#include <openssl/obj_mac.h>
#include <openssl/pem.h>
#include <openssl/x509.h>
#include <openssl/x509v3.h>

#include <QtCore/QByteArray>

#include <cstdio>
#include <cstring>

// ── clave + certificado auto-firmado EC P-256 (D14.1) ──────────────────────
static EVP_PKEY *clave_ec() {
    EVP_PKEY *pk = nullptr;
    EVP_PKEY_CTX *kctx = EVP_PKEY_CTX_new_id(EVP_PKEY_EC, nullptr);
    if (!kctx) return nullptr;
    bool ok = EVP_PKEY_keygen_init(kctx) > 0
        && EVP_PKEY_CTX_set_ec_paramgen_curve_nid(kctx, NID_X9_62_prime256v1) > 0
        && EVP_PKEY_keygen(kctx, &pk) > 0;
    EVP_PKEY_CTX_free(kctx);
    return ok ? pk : nullptr;
}

static X509 *certificado(EC_KEY *sin_usar, EVP_PKEY *pk) {
    (void)sin_usar;
    X509 *x = X509_new();
    if (!x) return nullptr;
    X509_set_version(x, 2);
    ASN1_INTEGER_set(X509_get_serialNumber(x), 1);
    X509_gmtime_adj(X509_getm_notBefore(x), 0);
    X509_gmtime_adj(X509_getm_notAfter(x), 60L * 60L * 24L * 365L);
    X509_set_pubkey(x, pk);
    X509_NAME *name = X509_get_subject_name(x);
    X509_NAME_add_entry_by_txt(name, "CN", MBSTRING_ASC,
                               (const unsigned char *)"navius-sim-canal", -1, -1, 0);
    X509_set_issuer_name(x, name);
    X509V3_CTX ctx;
    X509V3_set_ctx_nodb(&ctx);
    X509V3_set_ctx(&ctx, x, x, nullptr, nullptr, 0);
    X509_EXTENSION *bc = X509V3_EXT_conf_nid(nullptr, &ctx, NID_basic_constraints, "critical,CA:TRUE");
    if (bc) { X509_add_ext(x, bc, -1); X509_EXTENSION_free(bc); }
    if (X509_sign(x, pk, EVP_sha256()) <= 0) { X509_free(x); return nullptr; }
    if (X509_verify(x, pk) != 1) { X509_free(x); return nullptr; }
    return x;
}

// ── empaquetado actual: fmemopen sobre memoria nuestra ──────────────────────
static QByteArray empaquetar(X509 *x, EVP_PKEY *pk) {
    char crt[4096], clave[2048];
    QByteArray cert, clave_q;
    if (FILE *f = fmemopen(crt, sizeof crt, "w")) {
        if (PEM_write_X509(f, x) == 1) {
            fflush(f);   // con fmemopen, sin vaciar, el arreglo aún no tiene nada
            long n = ftell(f);
            if (n > 0 && n <= (long)sizeof crt) cert = QByteArray(crt, (int)n);
        }
        fclose(f);
    }
    if (FILE *f = fmemopen(clave, sizeof clave, "w")) {
        if (PEM_write_PrivateKey(f, pk, nullptr, nullptr, 0, nullptr, nullptr) == 1) {
            fflush(f);
            long n = ftell(f);
            if (n > 0 && n <= (long)sizeof clave) clave_q = QByteArray(clave, (int)n);
        }
        fclose(f);
    }
    if (cert.isEmpty() || clave_q.isEmpty()) return QByteArray();
    return cert + "\n---NAVIUS---\n" + clave_q;
}

// ── empaquetado que reventaba: BIO de memoria de OpenSSL ────────────────────
static QByteArray empaquetar_bio(X509 *x, EVP_PKEY *pk) {
    QByteArray out;
    BIO *bio = BIO_new(BIO_s_mem());
    if (!bio) return QByteArray();
    PEM_write_bio_X509(bio, x);
    {
        BUF_MEM *bm = nullptr;
        BIO_ctrl(bio, BIO_CTRL_INFO, 0, (char *)&bm);
        if (bm) out += QByteArray(bm->data, (int)bm->length);
    }
    out += "\n---NAVIUS---\n";
    BIO_reset(bio);
    PEM_write_bio_PrivateKey(bio, pk, nullptr, nullptr, 0, nullptr, nullptr);
    {
        BUF_MEM *bm = nullptr;
        BIO_ctrl(bio, BIO_CTRL_INFO, 0, (char *)&bm);
        if (bm) out += QByteArray(bm->data, (int)bm->length);
    }
    BIO_free(bio);
    return out;
}

static bool escribir(const char *ruta, const QByteArray &datos) {
    FILE *f = fopen(ruta, "wb");
    if (!f) return false;
    fwrite(datos.constData(), 1, (size_t)datos.size(), f);
    fclose(f);
    printf("escrito %s (%d bytes)\n", ruta, datos.size());
    return true;
}

int main(int argc, char **argv) {
    int desde = 1;
    bool bio = false;
    if (argc > 1 && strcmp(argv[1], "--bio") == 0) { bio = true; desde = 2; }
    const char *ruta_crt = argc > desde ? argv[desde] : "/tmp/navius_tls.crt";
    const char *ruta_key = argc > desde + 1 ? argv[desde + 1] : "/tmp/navius_tls.key";
    printf("empaquetado: %s\n", bio ? "BIO de memoria (el que reventaba)" : "fmemopen");

    EVP_PKEY *pk = clave_ec();
    if (!pk) { printf("keygen EC falla\n"); ERR_print_errors_fp(stdout); return 1; }
    printf("clave EC: %d bits, tipo %d\n", EVP_PKEY_bits(pk), EVP_PKEY_id(pk));

    X509 *x = certificado(nullptr, pk);
    if (!x) { printf("certificado falla\n"); ERR_print_errors_fp(stdout); return 1; }
    printf("certificado firmado y verificado\n");

    QByteArray paquete = bio ? empaquetar_bio(x, pk) : empaquetar(x, pk);
    X509_free(x);
    EVP_PKEY_free(pk);
    if (paquete.isEmpty()) { printf("HUMO DEL CERTIFICADO EC: FALLA (empaquetado vacío)\n"); return 1; }

    // Mismo corte que hace el Rust de `activar_impl` (split_once del separador).
    const QByteArray sep = "\n---NAVIUS---\n";
    const int donde = paquete.indexOf(sep);
    if (donde <= 0 || paquete.indexOf(sep, donde + 1) != -1) {
        printf("HUMO DEL CERTIFICADO EC: FALLA (separador ausente o duplicado)\n");
        return 1;
    }
    escribir(ruta_crt, paquete.left(donde));
    escribir(ruta_key, paquete.mid(donde + sep.size()));
    printf("HUMO DEL CERTIFICADO EC: OK\n");
    return 0;
}
