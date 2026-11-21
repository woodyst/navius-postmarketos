//! Filtro de origen de la escucha (D6): el canal vive en red local. La
//! defensa real es el pin-to-key; esto es profundidad — un chivato que no
//! puede alcanzar una IP no encaminhable ni recibe.

use std::net::IpAddr;

/// Loopback, privadas y enlace-local (IPv4 y IPv6). Cualquier otra cosa se
/// registra con motivo `origen_no_local` y se cierra antes del TLS.
pub fn origen_permitido(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 127 // loopback
                || o[0] == 10 // 10/8
                || (o[0] == 172 && (16..=31).contains(&o[1])) // 172.16/12
                || (o[0] == 192 && o[1] == 168) // 192.168/16
                || (o[0] == 169 && o[1] == 254) // enlace-local
        }
        IpAddr::V6(v6) => {
            // Una IPv4 incrustada (`::ffff:127.0.0.1`) no es una v6 cualquiera:
            // es la misma dirección vista por una pila dual. Qt la entrega tal
            // cual en `peerAddress()`, así que sin este paso el `127.0.0.1` de
            // siempre se leía como una v6 cualquiera y el canal se cerraba con
            // `origen_no_local` contra sí mismo — el primer apretón de manos
            // real del teléfono (20/11) murió ahí, con el túnel SSH por medio.
            if let Some(v4) = v6.to_ipv4_mapped() {
                return origen_permitido(&IpAddr::V4(v4));
            }
            let p = v6.to_bits();
            p == 1 // ::1 loopback
                // fe80::/10 de verdad: los 10 bits altos 1111_1110_10, o sea
                // fe80:: a febf::. Con la máscara de 16 bits solo entraba
                // fe80::, que es lo que reparte la pila, pero el comentario y
                // el rango no cuadraban.
                || (p >> 118) == 0x3fa
                || (p >> 121) == 0x7e // fc00::/7 unica-local (fc.. y fd..)
        }
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn privadas_y_enlace_local_entrantes() {
        for s in [
            "127.0.0.1",
            "127.31.9.9",
            "10.0.0.1",
            "10.255.255.255",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.23",
            "169.254.5.5",
            "::1",
            "fe80::1",
            "febf::1", // cierre de fe80::/10
            "fd12::34",
        ] {
            assert!(origen_permitido(&ip(s)), "{s} deberia entrar");
        }
    }

    #[test]
    fn ipv4_incrustada_sigue_las_reglas_de_su_ipv4() {
        // Es el formato que Qt da por una pila dual: el humo del teléfono
        // conecta por túnel y el origen llega así.
        for s in ["::ffff:127.0.0.1", "::ffff:10.42.0.7", "::ffff:192.168.1.9", "::ffff:169.254.1.1"] {
            assert!(origen_permitido(&ip(s)), "{s} debería entrar");
        }
        for s in ["::ffff:8.8.8.8", "::ffff:172.32.0.1"] {
            assert!(!origen_permitido(&ip(s)), "{s} no debería entrar");
        }
    }

    #[test]
    fn publicas_y_otras_reservadas_fuera() {
        for s in [
            "8.8.8.8",
            "203.0.113.5",
            "172.32.0.1", // fuera de 172.16/12
            "192.169.1.1",
            "11.0.0.1", // 10/8 no es 11/8
            "100.64.1.1", // CGNAT: no es red local del contrato
            "2001:4860::8888",
            "ff02::1",
            // Los prefijos que encapsulan una IPv4 dentro de una IPv6: la
            // dirección de origen puede esconder un origen público, y ninguno
            // de estos sale de la red local del contrato.
            "2002:7f00:0001::", // 6to4 (metaría una 127.0.0.1 si miráramos dentro)
            "2001::1",          // Teredo
            "64:ff9b::7f00:1",  // NAT64
            "::7f00:1",         // IPv4-compatible, deprecada: no es ::ffff/96
            "fec0::1",          // site-local (fuera de fe80::/10)
        ] {
            assert!(!origen_permitido(&ip(s)), "{s} deberia rechazarse");
        }
    }
}
