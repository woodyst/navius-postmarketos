import QtQuick 2.7
import Qt.labs.settings 1.0
import QtQuick.Controls 2.15

Item {
    id: wnd
    property real textScale: 1.0
    function ts(v) { return units.gu(v * textScale) }
    anchors.fill: parent
    visible: false
    z: 200

    property bool showAtStartup: true

    // Actualizar en cada deploy (formato: YYYY-MM-DD HH:mm:ss)
    readonly property string currentVersion: "2026-12-16 01:30:00"

    readonly property var changelog: [
        {
            date:    "16 diciembre 2026 · 01:30",
            changes: [
                { icon: "🧭", text: i18n.tr("Giro del mapa corregido: el ángulo se fija con precisión en cada posición real y el mapa gira hacia él de forma suave, sin giros a bandos ni saltos bruscos en curvas cerradas") },
                { icon: "🎛", text: i18n.tr("Nueva opción «Giro de mapa predictivo» en Ajustes: activada, el mapa anticipa el giro siguiendo la ruta; desactivada, sigue el rumbo de marcha sin anticipar") },
                { icon: "📍", text: i18n.tr("En simulación y reproducción de rutas el vehículo se dibuja sobre la posición real recibida, ya sin adelanto fantasma: los puntos de depuración coinciden con el coche") },
                { icon: "🛣", text: i18n.tr("Selección de ruta en tiempo real desde el Diseñador de rutas: al enviar e iniciar un fichero, la ruta también se carga como destino de navegación (ajuste a vía y giro predictivo activos durante la reproducción)") },
                { icon: "🐛", text: i18n.tr("Depuración del giro: comandos «cargarruta» y plano de ángulos con los dos puntos de posición que definen la dirección, el bisector real calculado y la línea del ángulo objetivo") },
                { icon: "🗺", text: i18n.tr("El bisector del giro ya no se contamina en horquillas: solo participan los tramos de ruta por delante, con atenuación suave en los bordes y línea virtual cuando falta un extremo") }
            ]
        },
        {
            date:    "10 diciembre 2026 · 15:00",
            changes: [
                { icon: "🧭", text: i18n.tr("El mapa gira de forma continua y anticipada en curvas: la orientación sale de la dirección de la ruta por delante, sin giros a bandos ni retraso al salir de una curva") },
                { icon: "📡", text: i18n.tr("Precisión de posición real (±X m) en la vista de velocidad: geoclue con estimación del HDOP y, de respaldo, la del NMEA del módem") },
                { icon: "🚨", text: i18n.tr("Avisos permanentes y legibles: radares de caché o no disponibles y recálculo de ruta pendiente se muestran en una línea propia sobre la barra de estado, sin solaparse con otros textos") },
                { icon: "🌗", text: i18n.tr("El modo día/noche se aplica al instante al cambiar la fuente de mapas (conexión, OSM Scout), sin esperar al siguiente ciclo") },
                { icon: "📶", text: i18n.tr("La vuelta de la conexión se detecta en menos de un minuto: el servidor de mapas se reintenta cada 60 s y se restaura solo") },
                { icon: "🗺", text: i18n.tr("OSM Scout: disponibilidad comprobada cada 15 s y arrancado automático al activarlo en Ajustes, sin ir a «Detectar» a mano") },
                { icon: "🔊", text: i18n.tr("La voz de las rotondas ya no cae al sintetizador de respaldo: piper-tts enlazado sin libfmt, compatible con cualquier versión de Alpine") }
            ]
        },
        {
            date:    "13 octubre 2026 · 16:00",
            changes: [
                { icon: "🌍", text: i18n.tr("La aplicación está de verdad en once idiomas: faltaban 239 textos por traducir y salían en castellano dentro de pantallas en otro idioma") },
                { icon: "🔎", text: i18n.tr("Si tu destino no aparece en la lista, ahora tienes un enlace para buscarlo en Google Maps sin volver a escribirlo") },
                { icon: "🌐", text: i18n.tr("Los resultados que están en otro país se agrupan aparte, en un desplegable, para que no se mezclen con los de aquí") },
                { icon: "🗺", text: i18n.tr("Google Maps dentro de la app: fuera los botones de «Cómo llegar», «Iniciar» y «Abrir aplicación», que llevaban a navegar donde no toca. Al elegir un sitio vuelves a la lista de destinos, y el nombre llega limpio") },
                { icon: "🛰", text: i18n.tr("Aviso claro cuando todavía no hay posición GPS, en vez de descubrirlo al calcular la ruta") },
                { icon: "⌨", text: i18n.tr("La lista de resultados ya no se queda debajo del teclado, y la flecha de volver atrás se ve como es debido") },
                { icon: "✉", text: i18n.tr("El correo de confirmación de la cuenta llega en tu idioma, y su enlace ya no se parte por la mitad") }
            ]
        },
        {
            date:    "2 mayo 2026 · 12:09",
            changes: [
                { icon: "📍", text: i18n.tr("Búsqueda de puntos de interés cerca de ti: gasolineras, parking, restaurantes, hoteles y más") },
                { icon: "🚦", text: i18n.tr("Detección automática de rutas más rápidas por tráfico durante la navegación") },
                { icon: "🗑",  text: i18n.tr("Opción para limpiar caché de Google Maps en el menú de Ajustes") },
                { icon: "🔔", text: i18n.tr("Pantalla de novedades al iniciar con opción para desactivarla en Ajustes") }
            ]
        }
    ]

    Settings {
        id: wndSettings
        category: "whatsNew"
        property string lastSeenVersion: ""
    }

    function checkShowAtStartup() {
        if (wnd.showAtStartup && wndSettings.lastSeenVersion !== currentVersion)
            wnd.visible = true
    }

    function show() { wnd.visible = true }

    function dismiss() {
        wndSettings.lastSeenVersion = currentVersion
        wnd.visible = false
    }

    // Fondo oscuro semitransparente
    Rectangle {
        anchors.fill: parent
        color: "#000000"
        opacity: 0.72
        MouseArea { anchors.fill: parent }
    }

    // Card centrado
    Rectangle {
        anchors.centerIn: parent
        width: Math.min(parent.width - units.gu(6), units.gu(44))
        height: cardCol.implicitHeight + units.gu(5)
        radius: units.gu(1.5)
        color: "#0D1B2A"
        border.color: "#1E3A5F"
        border.width: units.gu(0.1)

        // Franja de color superior (sin gradient para compat Qt5)
        Rectangle {
            anchors { top: parent.top; left: parent.left; right: parent.right }
            height: units.gu(0.4)
            radius: parent.radius
            color: "#1565C0"
        }

        Column {
            id: cardCol
            anchors {
                top: parent.top; left: parent.left; right: parent.right
                margins: units.gu(2.5)
                topMargin: units.gu(3)
            }
            spacing: units.gu(2)

            // Cabecera
            Column {
                width: parent.width
                spacing: units.gu(0.6)

                Label {
                    text: "🚀  " + i18n.tr("Novedades")
                    color: "white"
                    font.pixelSize: ts(2.4)
                    font.bold: true
                }

                Rectangle {
                    height: units.gu(2.4)
                    width: verLabel.implicitWidth + units.gu(2)
                    radius: units.gu(0.5)
                    color: "#1565C0"
                    Label {
                        id: verLabel
                        anchors.centerIn: parent
                        text: changelog[0].date
                        color: "#90CAF9"
                        font.pixelSize: ts(1.3)
                    }
                }
            }

            Rectangle { width: parent.width; height: units.gu(0.05); color: "#1E3A5F" }

            // Lista de cambios
            Column {
                width: parent.width
                spacing: units.gu(1.4)

                Repeater {
                    model: changelog[0].changes
                    delegate: Row {
                        width: parent.width
                        spacing: units.gu(1.2)

                        Label {
                            text: modelData.icon
                            font.pixelSize: ts(2)
                            anchors.top: parent.top
                        }

                        Label {
                            text: modelData.text
                            color: "#CFD8DC"
                            font.pixelSize: ts(1.55)
                            wrapMode: Text.WordWrap
                            width: parent.width - units.gu(3.2)
                        }
                    }
                }
            }

            Rectangle { width: parent.width; height: units.gu(0.05); color: "#1E3A5F" }

            Rectangle {
                width: parent.width
                height: units.gu(5.5)
                radius: units.gu(0.9)
                color: okArea.pressed ? "#0D47A1" : "#1565C0"

                Label {
                    anchors.centerIn: parent
                    text: i18n.tr("Entendido")
                    color: "white"
                    font.pixelSize: ts(1.8)
                    font.bold: true
                }

                MouseArea {
                    id: okArea
                    anchors.fill: parent
                    onClicked: wnd.dismiss()
                }
            }
        }
    }
}
