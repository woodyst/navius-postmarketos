#![recursion_limit = "4096"]

/*
 * Copyright (C) 2026  Edi
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation; version 3.
 *
 * navius is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <http://www.gnu.org/licenses/>.
 */

#[macro_use]
extern crate cstr;
#[macro_use]
extern crate qmetaobject;

use std::cell::RefCell;
use std::env;
use std::path::PathBuf;

use gettextrs::{bindtextdomain, textdomain};
use qmetaobject::*;
use cpp::cpp;

mod i18n_units;
mod nav_http;
mod nav_music;
mod nav_osk;
mod nav_power;
mod nav_proc;
mod nav_tile_cache;
mod nav_tracker;
mod nav_tts;
mod gps_reproductor;
mod qrc;
mod satellite_model;
mod sim_gps_feed;
mod sim_canal;
mod sim_ficheros;
mod telemetria;

use gps_reproductor::GpsReproductor;
use i18n_units::{NavI18n, NavUnits};
use nav_http::NavHttp;
use nav_osk::NavOsk;
use nav_power::NavPower;
use nav_proc::NavProc;
use nav_tile_cache::NavTileCache;
use nav_tracker::NavTracker;
use nav_tts::NavTts;
use satellite_model::SatelliteModel;
use sim_canal::SimCanalQObj;
use sim_gps_feed::SimGpsFeed;
use telemetria::Telemetria;

fn main() {
    // Allow QML XMLHttpRequest to read/write local file:// URLs (debug command file).
    env::set_var("QML_XHR_ALLOW_FILE_READ", "1");
    env::set_var("QML_XHR_ALLOW_FILE_WRITE", "1");
    env::set_var("QML_DISABLE_DISK_CACHE", "1");

    // URI geo: recibida al lanzar la app (p.ej. desde el "compartir ubicación"
    // de otra app, vía MimeType=x-scheme-handler/geo; del .desktop). Sustituye
    // al Content-Hub de Lomiri — ver Main.qml Component.onCompleted.
    let shared_uri = env::args().nth(1).unwrap_or_default();

    init_gettext();
    unsafe {
        cpp! { {
            #include <QtCore/QCoreApplication>
            #include <QtCore/QString>
        }}
        cpp! {[]{
            QCoreApplication::setOrganizationName(QStringLiteral("navius"));
            QCoreApplication::setOrganizationDomain(QStringLiteral("navius"));
            QCoreApplication::setApplicationName(QStringLiteral("navius"));
        }}
    }

    // Estilo QQC2 estándar del sistema (Suru era exclusivo del SDK Lomiri, no
    // existe en postmarketOS). Material viene siempre con qt5-qtquickcontrols2,
    // sin depender de ningún paquete extra.
    QQuickStyle::set_style("Material");
    qrc::load();

    qml_register_type::<SatelliteModel>(
        cstr!("Navius"),
        1, 0,
        cstr!("SatelliteModel"),
    );
    // Puerto de la fuente GPS planeada (historia 2.1). Misma superficie que
    // SatelliteModel: QML elige cuál de los dos alimenta a GpsSource.
    qml_register_type::<SimGpsFeed>(
        cstr!("Navius"),
        1, 0,
        cstr!("SimGpsFeed"),
    );
    // Lector del Fichero de simulación (historia 3.1): el Reproductor GPS.
    // NO es un adaptador del puerto (no expone `pos_*`): convierte un GPX en la
    // tanda que come `SimGpsFeed`. QML lo instancia sólo con la puerta de
    // depuración abierta y es el único que decide cuándo entra en la cola.
    qml_register_type::<GpsReproductor>(
        cstr!("Navius"),
        1, 0,
        cstr!("GpsReproductor"),
    );
    // Canal TLS de emparejamiento con el diseñador (historia 2.3). Solo se
    // activa desde la pantalla de Debug con la puerta de 2.2 abierta.
    qml_register_type::<SimCanalQObj>(
        cstr!("Navius"),
        1, 0,
        cstr!("SimCanal"),
    );
    // Telemetría pasiva (historia 4.1, AD-17): anillo de structs fijos por
    // tick, serialización sólo en el drenaje. QML la instancia SÓLO con la
    // puerta de depuración abierta (AD-19): apagada no existe el objeto.
    qml_register_type::<Telemetria>(
        cstr!("Navius"),
        1, 0,
        cstr!("Telemetria"),
    );
    qml_register_type::<NavHttp>(
        cstr!("Navius"),
        1, 0,
        cstr!("NavHttp"),
    );
    qml_register_type::<NavTracker>(
        cstr!("Navius"),
        1, 0,
        cstr!("NavTracker"),
    );
    qml_register_type::<NavTts>(
        cstr!("Navius"),
        1, 0,
        cstr!("NavTts"),
    );
    qml_register_type::<NavTileCache>(
        cstr!("Navius"),
        1, 0,
        cstr!("NavTileCache"),
    );
    qml_register_type::<NavPower>(
        cstr!("Navius"),
        1, 0,
        cstr!("NavPower"),
    );
    // Procesos auxiliares (visor Google Maps en Qt6, ver src/nav_proc.rs)
    qml_register_type::<NavProc>(
        cstr!("Navius"),
        1, 0,
        cstr!("NavProc"),
    );

    let mut engine = QmlEngine::new();

    // Instancia única: si ya hay un navius corriendo (nombre D-Bus ya reservado
    // en el bus de sesión), esta segunda instancia se cierra sin llegar a
    // cargar Main.qml, en vez de abrir una segunda app en paralelo.
    if already_running() {
        return;
    }

    // Versión mostrada: sale del paquete. El APKBUILD exporta NAVIUS_VERSION=$pkgver
    // al compilar, así el número solo se mantiene en un sitio (pkgver). En un
    // `cargo build` suelto, sin el APKBUILD, cae a la versión de Cargo.toml.
    let app_version = option_env!("NAVIUS_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
    engine.set_property("appVersion".into(), QString::from(app_version).into());
    // Plataforma del build, para que el servidor pueda dirigir un mensaje solo a las que
    // toque (ver migración 0021 de navius_server). Cada port es un binario distinto:
    // "pmos" aquí, "ut" y "android" en los suyos. Se puede forzar con NAVIUS_PLATFORM.
    engine.set_property(
        "appPlatform".into(),
        QString::from(option_env!("NAVIUS_PLATFORM").unwrap_or("pmos")).into(),
    );
    engine.set_property("sharedUri".into(), QString::from(shared_uri).into());

    // Puerta de la fuente GPS planeada (historia 2.2): la variable de entorno se
    // lee UNA vez al arrancar y NO se persiste; convive con el ajuste
    // persistente `appSettings.gpsSimReal` con esta precedencia (spec 2.2 D2):
    //   presente y «1»  → enciende al arrancar (el usuario puede apagar luego),
    //   presente y otro → apaga y FIJA la sesión (el guion pide «sin
    //                     simulador»: el interruptor se muestra bloqueado),
    //   ausente         → manda el ajuste persistente (camino normal).
    // La combinación vive en Main.qml (`simGpsRealActivo`); aquí sólo se exponen
    // las dos booleanas, y la única comparación está en el camino de la fuente
    // (AD-19).
    let var_sim_real = env::var("NAVIUS_GPS_SIM_REAL_ACTIVADO").ok();
    engine.set_property("gpsSimRealEntornoPresente".into(),
                        var_sim_real.is_some().into());
    engine.set_property("gpsSimRealEntornoForzado".into(),
                        gps_sim_real_activo(var_sim_real.as_deref()).into());
    // Parámetros del humo con secuencia estática (ver Main.qml): "lat,lon,n,cada_ms".
    let gps_sim_prueba = env::var("NAVIUS_GPS_SIM_PRUEBA").unwrap_or_default();
    engine.set_property("gpsSimPruebaEntorno".into(), QString::from(gps_sim_prueba).into());

    // Directorio de datos del usuario (antes hardcodeado a /home/phablet/.../
    // navius.woodyst en el click package). El QML usa dataDirPath para rutas
    // de fichero planas y dataDirUri (con prefijo file://) para XMLHttpRequest
    // (ver "File-based debug command system" en Main.qml).
    let home = env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    let data_dir_path  = format!("{home}/.local/share/navius");
    let data_dir_uri   = format!("file://{data_dir_path}");
    let cache_dir_path = format!("{home}/.cache/navius");
    engine.set_property("dataDirPath".into(),  QString::from(data_dir_path).into());
    engine.set_property("dataDirUri".into(),   QString::from(data_dir_uri).into());
    engine.set_property("cacheDirPath".into(), QString::from(cache_dir_path).into());

    // `units`/`i18n`: sustituyen a los objetos globales que Lomiri.Components
    // inyectaba en QML (ver src/i18n_units.rs). Se filtran (leak) para que
    // vivan el resto del proceso — QObjectPinned exige que el QObject no se
    // mueva en memoria mientras el motor QML lo tenga referenciado.
    let nav_units: &'static RefCell<NavUnits> = Box::leak(Box::new(RefCell::new(NavUnits::new())));
    let nav_i18n:  &'static RefCell<NavI18n>  = Box::leak(Box::new(RefCell::new(NavI18n::default())));
    engine.set_object_property("units".into(), unsafe { QObjectPinned::new(nav_units) });
    engine.set_object_property("i18n".into(),  unsafe { QObjectPinned::new(nav_i18n) });

    // `navOsk`: teclado en pantalla vía D-Bus propio de Phosh (ver
    // src/nav_osk.rs) — usado por qml/TextInput.qml (sombrea el TextInput de
    // QtQuick para todo el proyecto).
    let nav_osk: &'static RefCell<NavOsk> = Box::leak(Box::new(RefCell::new(NavOsk::default())));
    engine.set_object_property("navOsk".into(), unsafe { QObjectPinned::new(nav_osk) });

    // El plugin QML MapboxMap ahora viene del paquete del sistema
    // mapbox-gl-qml (usr/lib/qt5/qml/MapboxMap), ya en el import path por
    // defecto de Qt — no hace falta añadir ningún directorio extra.
    engine.add_import_path("qrc:/qml".into());
    engine.load_file("qrc:/qml/Main.qml".into());
    engine.exec();
}

// Reserva un nombre en el bus de sesión D-Bus (org.navius.App). Si ya está
// cogido, hay otra instancia viva y esta debe cederle el turno sin cargar QML.
fn already_running() -> bool {
    unsafe {
        cpp! { {
            #include <QtDBus/QDBusConnection>
            #include <QtCore/QString>
        }}
        cpp!([] -> bool as "bool" {
            return !QDBusConnection::sessionBus().registerService(
                QStringLiteral("org.navius.App"));
        })
    }
}

fn init_gettext() {
    let domain = "navius.woodyst";
    textdomain(domain).expect("Failed to set gettext domain");

    // Instalado como paquete apk normal: los .mo compilados van siempre a la
    // ruta estándar del sistema (a diferencia del click package de Ubuntu
    // Touch, donde el directorio de trabajo apuntaba al sandbox de la app).
    let path = PathBuf::from("/usr/share/locale");
    bindtextdomain(domain, path.to_str().unwrap()).expect("Failed to bind gettext domain");
}

/// Puerta de la fuente GPS planeada leída del entorno (historia 2.1, vía
/// prevista en la arquitectura; la 2.2 la acompaña con el ajuste persistente).
/// Extraída y testea­da suelta porque el interruptor invertido se leería en el
/// humo del teléfono como «el feed no hace nada», apuntando al sitio equivocado.
fn gps_sim_real_activo(valor: Option<&str>) -> bool {
    matches!(valor, Some("1"))
}

#[cfg(test)]
mod pruebas_puerta {
    use super::gps_sim_real_activo;

    #[test]
    fn solo_uno_enciende_la_puerta() {
        assert!(gps_sim_real_activo(Some("1")));
        assert!(!gps_sim_real_activo(None));       // variable ausente
        assert!(!gps_sim_real_activo(Some("")));   // vacía
        assert!(!gps_sim_real_activo(Some("0")));
        assert!(!gps_sim_real_activo(Some("true")));
        assert!(!gps_sim_real_activo(Some(" 1 "))); // sin espacios
    }

    #[test]
    fn la_presencia_es_distinta_del_valor() {
        // «presente» es sólo que la variable exista (aunque esté vacía): es lo
        // que bloquea el interruptor en la UI (spec 2.2 D2). El valor «1» es lo
        // que además enciende.
        let presente_vacio = Some(String::new());
        assert!(presente_vacio.is_some());
        assert!(!gps_sim_real_activo(presente_vacio.as_deref()));
        assert!(gps_sim_real_activo(Some(String::from("1")).as_deref()));
    }
}
