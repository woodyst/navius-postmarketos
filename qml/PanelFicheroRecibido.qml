/*
 * Copyright (C) 2026  Edi
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation; version 3.
 */

/*
 * Panel de decisión de un Fichero recibido por red (story 3.2b).
 *
 * Tres salidas explícitas y **ninguna de ellas implícita**: Iniciar, Descartar
 * definitivamente (D6: borra del dispositivo) y Ahora no (el Fichero se queda
 * listado y arrancable). Nada empieza sin un toque aquí: el fondo absorbe el
 * toque y no cierra, no hay descarte por gesto y no hay salida automática. Si el
 * teléfono no está en condiciones de decidir (se reproduce un Fichero o el canal
 * emite), este panel **no se abre** (D7): el Fichero se acepta y se lista en
 * silencio, y se ve en la lista.
 *
 * Vive detrás de la puerta de depuración (AD-19), como todo lo del canal.
 */

import QtQuick 2.7
import QtQuick.Controls 2.15
import QtQuick.Window 2.2

Item {
    id: panel
    property real textScale: 1.0
    function ts(v) { return units.gu(v * textScale) }
    visible: false

    // Nombre del Fichero recibido y su ficha en una línea (versión, fecha,
    // tamaño): lo justo para decidir sin abrir la lista.
    property string nombre: ""
    property string detalle: ""
    // Aviso de la última decisión que no se pudo completar (descarte fallido,
    // cola ocupada al iniciar…). El panel se queda abierto para que se lea.
    property string aviso: ""

    signal iniciar()
    signal descartar()
    signal ahoraNo()

    // Diana táctil ≥ 9 mm con la densidad real del panel (ver FicherosSim).
    // Suelo de la diana en unidades de layout. Medido en el epo2 (30/11): con
    // gu(7) los botones salían a 142-143 px físicos = 8,97-9,03 mm sobre los 402
    // ppi de la ficha del panel (el aparato no publica EDID, así que Qt deriva
    // 96 dpi y el término de la derecha nunca manda aquí). Cumplir por 0,03 mm
    // es cumplir por ruido: el suelo sube a gu(7.2) para que la cota de 9 mm
    // se pase con margen.
    readonly property real diana: Math.max(units.gu(7.2),
        Screen.pixelDensity > 0 && Screen.devicePixelRatio > 0
            ? Math.round(9 * Screen.pixelDensity / Screen.devicePixelRatio) : 0)

    // Fondo que absorbe el toque: no cierra ni deja pasar al mapa. La única
    // salida son los tres botones.
    Rectangle {
        anchors.fill: parent
        color: "#80000000"
        MouseArea { anchors.fill: parent }
    }

    Rectangle {
        anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
        height: col.implicitHeight + units.gu(2.5)
        color: "#0D1B2A"

        Rectangle {
            anchors { top: parent.top; left: parent.left; right: parent.right }
            height: units.gu(0.1); color: "#29B6F6"; opacity: 0.8
        }

        Column {
            id: col
            anchors {
                left: parent.left; right: parent.right
                top: parent.top
                margins: units.gu(1.5)
            }
            spacing: units.gu(1.2)

            Row {
                spacing: units.gu(1)
                Label { anchors.verticalCenter: parent.verticalCenter; text: "📄"; font.pixelSize: ts(2.2); color: "#29B6F6" }
                Label {
                    anchors.verticalCenter: parent.verticalCenter
                    width: col.width - ts(3)
                    wrapMode: Text.WordWrap
                    text: i18n.tr("Fichero recibido")
                    color: "white"; font.pixelSize: ts(1.8); font.bold: true
                }
            }

            Label {
                width: parent.width
                wrapMode: Text.WordWrap
                text: panel.nombre
                color: "white"; font.pixelSize: ts(1.7)
                elide: Text.ElideRight
            }

            Label {
                width: parent.width
                wrapMode: Text.WordWrap
                visible: panel.detalle.length > 0
                text: panel.detalle
                color: "#B0BEC5"; font.pixelSize: ts(1.4)
            }

            Label {
                width: parent.width
                wrapMode: Text.WordWrap
                text: i18n.tr("¿Qué hago con él? Nada se abre hasta que lo digas.")
                color: "#B0BEC5"; font.pixelSize: ts(1.4)
            }

            Label {
                width: parent.width
                wrapMode: Text.WordWrap
                visible: panel.aviso.length > 0
                text: panel.aviso
                color: "#EF9A9A"; font.pixelSize: ts(1.4)
            }

            Rectangle { width: parent.width; height: units.gu(0.05); color: "#263238" }

            // Salida principal: abrir y reproducir (mismo camino que `reproduce`).
            Rectangle {
                width: parent.width; height: panel.diana; radius: units.gu(0.8)
                color: iniciarArea.pressed ? "#1565C0" : "#1976D2"
                Label {
                    anchors.centerIn: parent
                    text: i18n.tr("Iniciar")
                    color: "white"; font.pixelSize: ts(1.7); font.bold: true
                }
                MouseArea {
                    id: iniciarArea
                    anchors.fill: parent
                    onClicked: panel.iniciar()
                }
            }

            // D6: borra del dispositivo. Se dice con esas palabras.
            Rectangle {
                width: parent.width; height: panel.diana; radius: units.gu(0.8)
                color: descartarArea.pressed ? "#5C1A1A" : "#3E2020"
                border.color: "#EF5350"; border.width: units.gu(0.1)
                Label {
                    anchors.centerIn: parent
                    text: i18n.tr("Descartar definitivamente")
                    color: "#EF9A9A"; font.pixelSize: ts(1.6); font.bold: true
                }
                MouseArea {
                    id: descartarArea
                    anchors.fill: parent
                    onClicked: panel.descartar()
                }
            }

            // Cerrar sin decidir: el Fichero sigue listado y arrancable.
            Rectangle {
                width: parent.width; height: panel.diana; radius: units.gu(0.8)
                color: ahoraArea.pressed ? "#1C2C3C" : "#263238"
                Label {
                    anchors.centerIn: parent
                    text: i18n.tr("Ahora no")
                    color: "#90A4AE"; font.pixelSize: ts(1.6)
                }
                MouseArea {
                    id: ahoraArea
                    anchors.fill: parent
                    onClicked: panel.ahoraNo()
                }
            }
        }
    }
}
