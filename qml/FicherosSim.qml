/*
 * Copyright (C) 2026  Edi
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation; version 3.
 */

/*
 * Lista de Ficheros del simulador (story 3.2b), dentro de «Sim GPS real».
 *
 * La lista **es el directorio** (D5): la publica el canal (`ficheros_json`) y
 * aquí sólo se pinta. No hay sondeo ni watcher —con la puerta apagada no puede
 * haber trabajo periódico—: se relee al abrir la sección, al llegar un
 * `file_ready` y tras descartar.
 *
 * Cada fila ofrece las dos salidas que caben en la lista: **Iniciar** (el mismo
 * camino que `reproduce <ruta>`: abre el Reproductor y la cola única del feed
 * entrega) y **Descartar definitivamente** (D6: borra del dispositivo). Nada
 * arranca solo: esto no emite ninguna señal hasta que hay un toque.
 *
 * Todo esto vive detrás de la puerta de depuración (AD-19): quien lo instancia
 * lo hace en la sección de Debug y con la puerta abierta.
 */

import QtQuick 2.7
import QtQuick.Controls 2.15
import QtQuick.Window 2.2

Item {
    id: lista
    property real textScale: 1.0
    function ts(v) { return units.gu(v * textScale) }

    // Colores inyectados (la paleta la tiene el panel; aquí no se adivina el tema).
    property color colorTexto:    "#FFFFFF"
    property color colorTextoSub: "#90A4AE"
    property color colorBorde:    "#37474F"
    property color colorAcento:   "#29B6F6"
    property color colorPeligro:  "#EF5350"

    // Lo único que sabe qué hay en el directorio.
    property var canalRef: null
    // 3.6 (D3): el Reproductor (Loader de Main) da las trazas grabadas. Con
    // la puerta apagada no hay objeto y la tabla simplemente no sale.
    property var reproductorRef: null
    property var trazas: []

    // Último Fichero que llegó **por el cable** en esta ejecución. Puede haber
    // llegado sin panel (D7: el teléfono estaba ocupado, se aceptó en
    // silencio): por eso la marca se ve aquí, en su fila.
    property string recibidoPorRed: ""

    // Último aviso de la lista (descarte que falló, cola ocupada al iniciar…).
    property string aviso: ""

    // Filas del listado, tal cual las publica el canal:
    // `{nombre, version, fecha_ms, tam, sha256}`.
    property var filas: []

    signal iniciarFichero(string nombre)
    signal descartarFichero(string nombre)
    // 3.3: mirar la trayectoria sin arrancar nada. La señal no hace nada por sí
    // sola: quien la escucha (Main.qml) es el único que tiene el Reproductor y
    // el mapa, y por eso el dibujo no vive aquí.
    signal previsualizarFichero(string nombre)
    /// 3.6: «Reproducir» de una traza grabada (la BD del tracker).
    signal reproducirBD(string id)

    // Diana táctil ≥ 9 mm con la densidad real del panel: un milímetro lógico
    // son `Screen.pixelDensity / devicePixelRatio` px y `units.gu(7)` son
    // 47,6 px lógicos en el teléfono (143 px físicos a 3× ≈ 9 mm). Se toma el
    // mayor de los dos para que en una pantalla densa no se quede corta.
    // Suelo de la diana en unidades de layout. Medido en el epo2 (30/11): con
    // gu(7) los botones salían a 142-143 px físicos = 8,97-9,03 mm sobre los 402
    // ppi de la ficha del panel (el aparato no publica EDID, así que Qt deriva
    // 96 dpi y el término de la derecha nunca manda aquí). Cumplir por 0,03 mm
    // es cumplir por ruido: el suelo sube a gu(7.2) para que la cota de 9 mm
    // se pase con margen.
    readonly property real diana: Math.max(units.gu(7.2),
        Screen.pixelDensity > 0 && Screen.devicePixelRatio > 0
            ? Math.round(9 * Screen.pixelDensity / Screen.devicePixelRatio) : 0)

    implicitHeight: col.implicitHeight

    // ── Refresco (sin sondeo, D5) ─────────────────────────────────────────
    function refrescar() {
        // 3.6: las trazas se leen del Reproductor; sin objeto no hay tabla.
        lista.trazas = []
        if (lista.reproductorRef) {
            try {
                lista.trazas = JSON.parse(lista.reproductorRef.tracks_json()) || []
            } catch (e) {
                lista.trazas = []
            }
        }
        if (!lista.canalRef) {
            lista.filas = []
            return
        }
        try {
            lista.filas = JSON.parse(lista.canalRef.ficheros_json()) || []
            lista.aviso = ""
        } catch (e) {
            lista.filas = []
            lista.aviso = i18n.tr("No se pudo leer la lista de Ficheros: el canal no contestó.")
        }
    }

    // «Lo que la ficha da», en palabras: versión, fecha y tamaño (y el sha que
    // guardó el aterrizaje). El número de ticks no lo trae la ficha lateral:
    // contarlo exigiría escanear el GPX, que es justo lo que la lista evita.
    // El prefijo del sha es para que se pueda cotejar a ojo.
    function detalle(nombre) {
        if (lista.filas.length === 0) lista.refrescar()
        for (var i = 0; i < lista.filas.length; i++) {
            if (lista.filas[i].nombre === nombre) return lista.detalleFila(lista.filas[i])
        }
        return ""
    }

    // Una fila del modelo, en las mismas palabras que `detalle(nombre)`.

    function tamTexto(n) {
        if (!n || n <= 0) return "0 B"
        if (n >= 1048576) return (n / 1048576).toFixed(1).replace(".", ",") + " MB"
        if (n >= 1024) return Math.round(n / 1024) + " kB"
        return n + " B"
    }

    function fechaTexto(ms) {
        if (!ms || ms <= 0) return i18n.tr("fecha desconocida")
        return Qt.formatDateTime(new Date(ms), "dd/MM/yyyy HH:mm")
    }

    // Al abrirse (la sección se despliega) y cuando llega un Fichero nuevo. No
    // hay temporizador: con la puerta apagada no corre nada.
    onVisibleChanged: if (visible) lista.refrescar()
    onRecibidoPorRedChanged: if (visible) lista.refrescar()
    Component.onCompleted: if (visible) lista.refrescar()

    Column {
        id: col
        width: parent.width
        spacing: units.gu(1)

        Label {
            width: parent.width
            wrapMode: Text.WordWrap
            text: i18n.tr("Ficheros del simulador")
            color: lista.colorTexto
            font.pixelSize: ts(1.8)
            font.bold: true
        }

        Label {
            width: parent.width
            wrapMode: Text.WordWrap
            text: i18n.tr("Lo que hay en el dispositivo. Se envían desde el diseñador; aquí se abren o se borran del teléfono.")
            color: lista.colorTextoSub
            font.pixelSize: ts(1.3)
        }

        // Estado vacío: que se vea que no hay y cómo se manda uno.
        Label {
            width: parent.width
            wrapMode: Text.WordWrap
            visible: lista.filas.length === 0
            text: i18n.tr("No hay Ficheros. En el diseñador, «Enviar» deja el Fichero aquí; «Enviar e iniciar» lo abre al llegar.")
            color: lista.colorTextoSub
            font.pixelSize: ts(1.4)
        }

        Label {
            width: parent.width
            wrapMode: Text.WordWrap
            visible: lista.aviso.length > 0
            text: lista.aviso
            color: lista.colorPeligro
            font.pixelSize: ts(1.3)
        }

        Repeater {
            model: lista.filas
            delegate: Rectangle {
                id: fila
                width: col.width
                height: filaCol.implicitHeight + units.gu(1.6)
                color: "transparent"

                Rectangle {
                    anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
                    height: 1
                    color: lista.colorBorde
                }

                Column {
                    id: filaCol
                    width: parent.width
                    spacing: units.gu(0.4)

                    Label {
                        width: parent.width
                        text: modelData.nombre
                        color: lista.colorTexto
                        font.pixelSize: ts(1.7)
                        elide: Text.ElideRight
                    }

                    Label {
                        width: parent.width
                        wrapMode: Text.WordWrap
                        text: lista.detalleFila(modelData)
                        color: lista.colorTextoSub
                        font.pixelSize: ts(1.3)
                    }

                    // D7: llegó por el cable y no se preguntó (o se cerró sin
                    // decidir). El Fichero está aquí y se puede arrancar.
                    Label {
                        width: parent.width
                        wrapMode: Text.WordWrap
                        visible: modelData.nombre === lista.recibidoPorRed
                        text: i18n.tr("Recibido por red · sin decidir")
                        color: lista.colorAcento
                        font.pixelSize: ts(1.3)
                    }

                    // D6 de la 3.3: tres acciones en la fila, en DOS líneas.
                    //
                    // Medido sobre el QML, no sobre una captura: la pantalla
                    // del teléfono son 360 px lógicos (1080/3), `prefCol` deja
                    // 2gu por lado y la lista otros 2gu de margen, así que la
                    // fila mide 305,6 px y 1gu = 6,8 px (src/i18n_units.rs).
                    // Tres botones en UNA línea con dos separaciones de gu(1)
                    // dejan (305,6 − 13,6)/3 = 97,3 px cada uno: la diana se
                    // cumple de sobra (97,3 × 47,6 px = 18,4 × 9 mm), pero
                    // «Descartar definitivamente» a ts(1,4) pide ~120 px de
                    // texto más relleno y saldría recortado — y esa palabra es
                    // el contrato de lo que hace. Así que la fila se parte en
                    // dos: arriba las dos acciones no destructivas, abajo el
                    // borrado a todo el ancho. Todas las dianas ≥ 9 mm (47,6 px
                    // lógicos, la misma cuenta que `lista.diana`).
                    Row {
                        width: parent.width
                        spacing: units.gu(1)

                        // 3.3: mirar sin arrancar. Cierra Ajustes y dibuja la
                        // trayectoria; no toca la cola del feed.
                        Rectangle {
                            id: btnPrevisualizar
                            width: (parent.width - parent.spacing) / 2
                            height: Math.max(lista.diana, previsualizarTxt.implicitHeight + units.gu(1.2))
                            radius: units.gu(0.6)
                            color: "transparent"
                            border.color: lista.colorAcento
                            border.width: units.gu(0.12)
                            Label {
                                id: previsualizarTxt
                                anchors.centerIn: parent
                                text: i18n.tr("Previsualizar")
                                color: lista.colorAcento
                                font.pixelSize: ts(1.4)
                            }
                            MouseArea {
                                anchors.fill: parent
                                onClicked: lista.previsualizarFichero(modelData.nombre)
                            }
                        }

                        Rectangle {
                            id: btnIniciar
                            width: (parent.width - parent.spacing) / 2
                            height: Math.max(lista.diana, iniciarTxt.implicitHeight + units.gu(1.2))
                            radius: units.gu(0.6)
                            color: lista.colorAcento
                            Label {
                                id: iniciarTxt
                                anchors.centerIn: parent
                                text: i18n.tr("Iniciar")
                                color: "white"
                                font.pixelSize: ts(1.4)
                                font.bold: true
                            }
                            MouseArea {
                                anchors.fill: parent
                                onClicked: lista.iniciarFichero(modelData.nombre)
                            }
                        }
                    }

                    Row {
                        width: parent.width

                        // D6: borra del dispositivo. Se dice así, con esas
                        // palabras, porque eso es lo que hace.
                        Rectangle {
                            width: parent.width
                            height: btnIniciar.height
                            radius: units.gu(0.6)
                            color: "transparent"
                            border.color: lista.colorPeligro
                            border.width: units.gu(0.12)
                            Label {
                                anchors.centerIn: parent
                                width: parent.width - units.gu(1.5)
                                horizontalAlignment: Text.AlignHCenter
                                elide: Text.ElideRight
                                text: i18n.tr("Descartar definitivamente")
                                color: lista.colorPeligro
                                font.pixelSize: ts(1.4)
                            }
                            MouseArea {
                                anchors.fill: parent
                                onClicked: lista.descartarFichero(modelData.nombre)
                            }
                        }
                    }
                }
            }
        }

        // ── 3.6 (D3): Trazas grabadas ─────────────────────────────────
        // La BD del tracker (NavTracker) es la fuente de las trazas reales:
        // aquí se listan y se reproducen EN CRUDO —sin sintéticos, con la
        // precisión declarada (5 m) y los saltos sin rellenar— por la misma
        // puerta del GPS real (nunca trackReplayMode/simRoute, S-3).
        Label {
            width: parent.width
            wrapMode: Text.WordWrap
            visible: lista.reproductorRef !== null
            text: i18n.tr("Trazas grabadas")
            color: lista.colorTexto
            font.pixelSize: ts(1.8)
            font.bold: true
        }

        Label {
            width: parent.width
            wrapMode: Text.WordWrap
            visible: lista.reproductorRef !== null && lista.trazas.length === 0
            text: i18n.tr("No hay trazas grabadas. Se graban desde la barra de navegación (el punto rojo).")
            color: lista.colorTextoSub
            font.pixelSize: ts(1.4)
        }

        Repeater {
            model: lista.trazas
            delegate: Rectangle {
                width: col.width
                height: filaBD.implicitHeight + units.gu(1.6)
                color: "transparent"

                Column {
                    id: filaBD
                    width: parent.width
                    spacing: units.gu(0.4)

                    Label {
                        width: parent.width
                        wrapMode: Text.WordWrap
                        text: modelData.nombre || i18n.tr("traza sin nombre")
                        color: lista.colorTexto
                        font.pixelSize: ts(1.5)
                        font.bold: true
                    }
                    Label {
                        width: parent.width
                        text: modelData.fecha + " · " + (modelData.puntos || 0)
                              + " " + i18n.tr("puntos")
                        color: lista.colorTextoSub
                        font.pixelSize: ts(1.3)
                    }
                    Button {
                        text: i18n.tr("Reproducir")
                        height: Math.max(lista.diana, implicitHeight)
                        // `colorText` no existe en este motor (la build lo
                        // rechaza al cargar: «non-existent property»); el
                        // contenido se pinta como en ControlesReproduccion.
                        contentItem: Text {
                            text: parent.text
                            color: "white"
                            horizontalAlignment: Text.AlignHCenter
                            verticalAlignment: Text.AlignVCenter
                            font.pixelSize: ts(1.5)
                        }
                        background: Rectangle {
                            color: lista.colorAcento
                            radius: units.gu(0.6)
                        }
                        onClicked: lista.reproducirBD(modelData.id)
                    }
                }
            }
        }
    }

    // Una fila del modelo, en las mismas palabras que `detalle(nombre)`.
    function detalleFila(f) {
        // `i18n.tr` del teléfono sustituye con `.arg`? No: en este motor es
        // `gettext` y sólo traduce la cadena, así que el dato se concatena.
        var version = (f.version && f.version.length > 0)
                      ? i18n.tr("versión") + " " + f.version
                      : i18n.tr("sin versión declarada")
        return version + " · " + lista.fechaTexto(f.fecha_ms) + " · " + lista.tamTexto(f.tam)
               + (f.sha256 && f.sha256.length > 0 ? " · sha " + f.sha256.substring(0, 8) : "")
    }
}
