// Humo del certificado del canal (2.3, D14.1) sin Qt: exactamente la misma
// OpenSSL C API que `navius_canal_certificado_ec`, y escribe los PEM para que
// `escucha_humo` compruebe después si Qt 5.15 los carga de verdad.
//
//   g++ -fPIC tests/cert_ec_humo.cpp $(pkg-config --cflags --libs openssl) -o /tmp/cert_ec_humo
//   /tmp/cert_ec_humo /tmp/navius_tls.crt /tmp/navius_tls.key
#include <openssl/ec.h>
#include <openssl/err.h>
#include <openssl/evp.h>
#include <openssl/obj_mac.h>
#include <openssl/pem.h>
#include <openssl/x509.h>
#include <openssl/x509v3.h>
#include <cstdio>
#include <cstring>

int main(int argc, char **argv) {
    const char *ruta_crt = argc > 1 ? argv[1] : "/tmp/navius_tls.crt";
    const char *ruta_key = argc > 2 ? argv[2] : "/tmp/navius_tls.key";
    int fallos = 0;

    EVP_PKEY *pk = nullptr;
    EVP_PKEY_CTX *kctx = EVP_PKEY_CTX_new_id(EVP_PKEY_EC, nullptr);
    if (!kctx) { printf("CTX_NEW_ID falla\n"); ERR_print_errors_fp(stdout); return 1; }
    bool ok = EVP_PKEY_keygen_init(kctx) > 0
        && EVP_PKEY_CTX_set_ec_paramgen_curve_nid(kctx, NID_X9_62_prime256v1) > 0
        && EVP_PKEY_keygen(kctx, &pk) > 0;
    EVP_PKEY_CTX_free(kctx);
    if (!ok || !pk) { printf("keygen EC falla\n"); ERR_print_errors_fp(stdout); return 1; }
    printf("clave EC: %d bits, tipo %d\n", EVP_PKEY_bits(pk), EVP_PKEY_id(pk));

    X509 *x = X509_new();
    X509_set_version(x, 2);
    ASN1_INTEGER_set(X509_get_serialNumber(x), 1);
    X509_gmtime_adj(X509_getm_notBefore(x), 0);
    X509_gmtime_adj(X509_getm_notAfter(x), 60L*60L*24L*365L);
    X509_set_pubkey(x, pk);
    X509_NAME *name = X509_get_subject_name(x);
    X509_NAME_add_entry_by_txt(name, "CN", MBSTRING_ASC, (const unsigned char*)"navius-sim-canal", -1, -1, 0);
    X509_set_issuer_name(x, name);
    X509V3_CTX ctx; X509V3_set_ctx_nodb(&ctx); X509V3_set_ctx(&ctx, x, x, nullptr, nullptr, 0);
    X509_EXTENSION *bc = X509V3_EXT_conf_nid(nullptr, &ctx, NID_basic_constraints, "critical,CA:TRUE");
    if (bc) { X509_add_ext(x, bc, -1); X509_EXTENSION_free(bc); }
    if (X509_sign(x, pk, EVP_sha256()) <= 0) { printf("X509_sign falla\n"); ERR_print_errors_fp(stdout); fallos++; }
    else if (X509_verify(x, pk) != 1) { printf("X509_verify falla\n"); fallos++; }
    else printf("certificado firmado y verificado\n");

    FILE *f = fopen(ruta_crt, "wb");
    if (f) { PEM_write_X509(f, x); fclose(f); printf("escrito %s\n", ruta_crt); }
    f = fopen(ruta_key, "wb");
    if (f) { PEM_write_PrivateKey(f, pk, nullptr, nullptr, 0, nullptr, nullptr); fclose(f); printf("escrito %s\n", ruta_key); }
    X509_free(x); EVP_PKEY_free(pk);
    printf(fallos ? "HUMO DEL CERTIFICADO EC: FALLA\n" : "HUMO DEL CERTIFICADO EC: OK\n");
    return fallos ? 1 : 0;
}
