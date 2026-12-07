// Versiones en todos los imports: el repo entero las declara y el runtime de
// la build las exige («Library import requires a version», tres veces por
// fichero). El lint de Qt 6 no se queja sin versión: sólo cargar la GUI lo ve.
import QtQuick 2.12
import QtQuick.Controls 2.15
import QtQuick.Layouts 1.15

// Controles de reproducción locales (3.4, FR-21).
//
// Píldora flotante sobre el mapa con el estado en una línea; al tocarla se
// despliega la barra completa (anterior, siguiente, desplegable «ir a»,
// velocidad, Detener). Oculta por defecto: el AC pide que no interfieran con
// la navegación y se recuperen en un gesto —el doble toque largo lo maneja
// Main.qml, que es donde vive el mapa y sus gestos.
//
// La trampa de la 3.3 vale aquí también: en QML la binding de `text` se
// evalúa aunque `visible` sea false, así que todo acceso a `feed` (el JSON
// del estado) pasa por `d`, que nunca es nulo.
Item {
    id: root

    /// El feed (`SimGpsFeed`) o null. Nunca dereferenciar sin pasar por `d`.
    property var feed: null
    /// Resumen del fichero activo (de `abrir`), o null.
    property var resumen: null
    /// Lo pide Main.qml: cerrar todo y devolver el control al hardware (D5).
    signal detener()
    /// Lo pide Main.qml: los controles se han oculto ( gestures de Main ).
    signal ocultar()

    // ── Estado, leído del feed cada segundo mientras haya sesión ──────────
    // El contador va en la propia binding (expresión coma): sin él la
    // propiedad no dependa de nada y el Timer no la reevalúe nunca.
    property var d: (feedChangedTick, feed && typeof feed === "object")
                    ? JSON.parse(feed.estado()) : ({})
    readonly property bool activo: d.activo === true
    readonly property bool pausado: d.pausado === true
    readonly property int n: (d.n !== undefined) ? d.n : 0
    readonly property int total: (d.ticks !== undefined) ? d.ticks : 0
    readonly property int factor: (d.factor_x100 !== undefined) ? d.factor_x100 : 100

    Timer {
        // Corre mientras el cartón esté visible, SIN depender de `activo`:
        // `activo` se lee de `d`, y `d` sólo se reevalúa con este contador —
        // condicionarlo por `activo` era un callejón sin salida: sin lectura
        // no hay activo, y sin activo no hay lectura (la píldora se quedaba
        // en «sesión» con el feed sonando, medido en pantalla el 7/12).
        interval: 1000; running: root.visible
        repeat: true; triggeredOnStart: true
        onTriggered: root.feedChangedTick++
    }
    // Contador que fuerza a reevaluar `d` cada segundo (las propiedades de
    // QtObject no notifican; el estado se lee a pulso, como el ack del humo).
    property int feedChangedTick: 0

    // ── Píldora (contraída) ───────────────────────────────────────────────
    readonly property color fondo: "#CC0D0D1A"
    readonly property color acento: "#29B6F6"

    Rectangle {
        id: pilula
        visible: root.visible && !barraExpandida
        anchors {
            horizontalCenter: parent.horizontalCenter
            bottom: parent.bottom
            bottomMargin: units.gu(3)
        }
        width: Math.max(pilulaLabel.implicitWidth + units.gu(6), units.gu(24))
        height: units.gu(7)
        radius: height / 2
        color: root.fondo
        border.color: root.acento
        border.width: Math.max(1, Math.round(units.gu(0.3)))

        Text {
            id: pilulaLabel
            anchors.centerIn: parent
            text: root.activo
                  ? (root.pausado ? "⏸ " : "▶ ") + root.n + "/" + root.total
                  : "▶ sesión"
            color: "white"
            font.pixelSize: units.gu(3)
        }
        MouseArea {
            anchors.fill: parent
            onClicked: barraExpandida = true
        }
    }

    // ── Barra expandida ───────────────────────────────────────────────────
    property bool barraExpandida: false

    Rectangle {
        id: barra
        visible: root.visible && barraExpandida
        anchors {
            horizontalCenter: parent.horizontalCenter
            bottom: parent.bottom
            bottomMargin: units.gu(2)
        }
        // El ancho sale de la Column, no del Rectangle: un Rectangle sin
        // contenido tiene `implicitWidth/Height` 0, y `Math.min(…, 0)` daba
        // una barra de 0 px de fondo con los controles flotando sobre el
        // mapa (medido en pantalla el 7/12, captura 03-barra).
        width: Math.min(parent.width - units.gu(2),
                        columna.implicitWidth + units.gu(3))
        height: columna.implicitHeight + units.gu(3)
        radius: units.gu(2)
        color: root.fondo
        border.color: root.acento
        border.width: Math.max(1, Math.round(units.gu(0.3)))

        ColumnLayout {
            id: columna
            anchors {
                centerIn: parent
                margins: units.gu(1.5)
            }
            // La Column dentro del Rectangle también se come el alto: con
            // preferredHeight en las filas y en la propia Column, lo que se
            // mide en pantalla es lo que se declara.
            Layout.preferredHeight: implicitHeight
            spacing: units.gu(1)

            // Fila 1: transporte
            RowLayout {
                Layout.alignment: Qt.AlignHCenter
                Layout.preferredHeight: Math.max(units.gu(7.2), implicitHeight)
                spacing: units.gu(1)

                Repeater {
                    model: [
                        { txt: "⏮", accion: "retroceder" },
                        { txt: root.pausado ? "▶" : "⏸", accion: "pausa" },
                        { txt: "⏭", accion: "avanzar" }
                    ]
                    delegate: Button {
                        text: modelData.txt
                        flat: true
                        Layout.preferredWidth: Math.max(units.gu(7.2), implicitWidth)
                        Layout.preferredHeight: Math.max(units.gu(7.2), implicitHeight)
                        font.pixelSize: units.gu(3.4)
                        contentItem: Text {
                            text: parent.text
                            color: "white"
                            horizontalAlignment: Text.AlignHCenter
                            verticalAlignment: Text.AlignVCenter
                            font: parent.font
                        }
                        background: Rectangle { color: "transparent" }
                        onClicked: root._transporte(modelData.accion)
                    }
                }
            }

            // Fila 2: «ir a» (desplegable) y velocidad
            RowLayout {
                Layout.alignment: Qt.AlignHCenter
                Layout.preferredHeight: Math.max(units.gu(7.2), implicitHeight)
                spacing: units.gu(1)

                ComboBox {
                    id: desplegableIrA
                    Layout.preferredWidth: units.gu(22)
                    Layout.preferredHeight: Math.max(units.gu(7.2), implicitHeight)
                    model: root._puntosIrA()
                    textRole: "texto"
                    displayText:currentIndex === -1 ? "ir a…" : currentText
                    onActivated: function(index) {
                        var sel = root._puntosIrA()[index]
                        if (sel && sel.t_ms !== undefined) root._saltar(sel.t_ms)
                        currentIndex = -1
                    }
                }
                Repeater {
                    model: [
                        { txt: "1×", x100: 100 },
                        { txt: "1,5×", x100: 150 },
                        { txt: "2×", x100: 200 }
                    ]
                    delegate: Button {
                        text: modelData.txt
                        flat: true
                        Layout.preferredWidth: Math.max(units.gu(7.2), implicitWidth)
                        Layout.preferredHeight: Math.max(units.gu(7.2), implicitHeight)
                        font.pixelSize: units.gu(3)
                        font.bold: modelData.x100 === root.factor
                        contentItem: Text {
                            text: parent.text
                            color: modelData.x100 === root.factor ? root.acento : "white"
                            horizontalAlignment: Text.AlignHCenter
                            verticalAlignment: Text.AlignVCenter
                            font: parent.font
                        }
                        background: Rectangle {
                            color: modelData.x100 === root.factor ? "#3329B6F6" : "transparent"
                            radius: units.gu(1)
                        }
                        onClicked: root._velocidad(modelData.x100)
                    }
                }
            }

            // Fila 3: Detener y cerrar
            RowLayout {
                Layout.alignment: Qt.AlignHCenter
                Layout.preferredHeight: Math.max(units.gu(7.2), implicitHeight)
                spacing: units.gu(1)
                Button {
                    text: "■ Detener"
                    // Detener es el único botón con fondo pintado, así que es
                    // el único que se puede MEDIR: el fondo se le fija en vez
                    // de esperar a que el layout le ceda altura (dos pasadas
                    // con Layout.preferredHeight dieron 116 px = 7,33 mm).
                    // `height:` explícito, que es lo que usaron los botones de
                    // FicherosSim (3.2b) y lo que sí llegó al píxel: con
                    // implicit/preferred el layout de la fila devolvía 116 px.
                    height: Math.max(units.gu(7.2), implicitHeight)
                    font.pixelSize: units.gu(3)
                    contentItem: Text {
                        text: parent.text
                        color: "#FF5252"
                        horizontalAlignment: Text.AlignHCenter
                        verticalAlignment: Text.AlignVCenter
                        font: parent.font
                    }
                    background: Rectangle {
                        color: "#22FF5252"
                        border.color: "#FF5252"
                        border.width: Math.max(1, Math.round(units.gu(0.3)))
                        radius: units.gu(1)
                    }
                    onClicked: root.detener()
                }
                Button {
                    text: "✕"
                    implicitWidth: Math.max(units.gu(7.2), implicitWidth)
                    implicitHeight: Math.max(units.gu(7.2), implicitHeight)
                    flat: true
                    font.pixelSize: units.gu(3.4)
                    contentItem: Text {
                        text: parent.text
                        color: "white"
                        horizontalAlignment: Text.AlignHCenter
                        verticalAlignment: Text.AlignVCenter
                        font: parent.font
                    }
                    background: Rectangle { color: "transparent" }
                    onClicked: { barraExpandida = false; root.ocultar() }
                }
            }
        }
    }

    // ── Acciones: todas pasan por el feed; el orquestador es Main.qml ─────
    function _transporte(accion) {
        if (!feed) return ""
        if (accion === "pausa") {
            return pausado ? feed.reanudar() : feed.pausar()
        }
        if (accion === "retroceder") return feed.retroceder()
        if (accion === "avanzar") return feed.avanzar()
        return ""
    }
    function _velocidad(x100) {
        if (!feed) return ""
        return feed.velocidad(x100)
    }
    function _saltar(t_ms) {
        if (!feed) return ""
        return feed.saltar_a(t_ms)
    }

    // Puntos del desplegable «ir a» (D3): marcas del fichero si el resumen
    // las trae y, siempre, saltos temporales cada 5 min (t+0:00, t+5:00…).
    // Sin sesión activa la lista sale vacía: el desplegable se queda en
    // «ir a…» y no hay nada que dereferenciar (la trampa de la 3.3).
    function _puntosIrA() {
        if (!activo || total <= 0) return []
        var pts = []
        var paso = 5 * 60 * 1000
        var dur = (resumen && resumen.duracion_ms !== undefined) ? resumen.duracion_ms : 0
        for (var t = 0; t <= dur + paso; t += paso) {
            pts.push({ texto: "t+" + Math.floor(t / 60000) + ":" +
                       ("0" + Math.floor((t % 60000) / 1000)).slice(-2),
                       t_ms: t })
        }
        if (resumen && resumen.hora_inicio_ms !== undefined) {
            pts.unshift({ texto: "inicio", t_ms: 0 })
        }
        return pts
    }
}
