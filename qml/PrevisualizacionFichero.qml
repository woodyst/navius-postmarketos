/*
 * Copyright (C) 2026  Edi
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation; version 3.
 */

/*
 * Cartón de la previsualización de un Fichero (story 3.3).
 *
 * Enseña lo que el Reproductor ya sabía al abrir —versión, duración, distancia,
 * ticks con y sin fix, huecos y hora de inicio— **sin haber arrancado nada**: la
 * previsualización abre, pide la tanda, cierra y deja aquí el resumen. «Iniciar»
 * entra por el mismo camino que la lista (`_iniciarFicheroLocal` de Main.qml) y
 * «Volver» cierra esto y devuelve a Ajustes, donde estaba.
 *
 * Este fichero NO sabe de mapas ni de capas: sólo pinta `datos`. Todo el estado
 * y el dibujo viven en Main.qml, que es donde está el mapa; aquí no se pide
 * ningún tick ni se toca el feed.
 */

import QtQuick 2.7
import QtQuick.Controls 2.15
import QtQuick.Window 2.2

Item {
    id: carton
    property real textScale: 1.0
    function ts(v) { return units.gu(v * textScale) }

    // Lo que hay que contar. Con `ok:false`, `error` y `que_hacer` del lector.
    //   {ok, nombre, version, n, ticks_entregables, duracion_ms, distancia_m,
    //    hora_inicio, huecos, ticks_sinteticos, intervalo_nominal_ms,
    //    avisos_n, camaraQuieta, error, que_hacer}
    property var datos: ({})

    // `datos` puede llegar como `null` (Main.qml lo pone a null al cerrar, y un
    // `var` admite cualquier cosa). En QML la binding de `text` se evalúa
    // aunque `visible` sea falso, así que cada `datos.huecos` sin guarda reventó
    // con «Value is null» nada más arrancar: el guion lo ignoró porque mira el
    // acuse de Debug, no el cartón. `d` es el acceso de siempre pero nunca nulo.
    readonly property var d: (carton.datos && typeof carton.datos === "object")
                             ? carton.datos : ({})

    // Diana táctil ≥ 9 mm con la densidad real: un milímetro son
    // `Screen.pixelDensity / devicePixelRatio` px lógicos. Es la MISMA cuenta
    // que la lista de Ficheros (FicherosSim.qml): dos dianas distintas en la
    // misma pantalla serían dos reglas.
    // Suelo de la diana en unidades de layout. Medido en el epo2 (30/11): con
    // gu(7) los botones salían a 142-143 px físicos = 8,97-9,03 mm sobre los 402
    // ppi de la ficha del panel (el aparato no publica EDID, así que Qt deriva
    // 96 dpi y el término de la derecha nunca manda aquí). Cumplir por 0,03 mm
    // es cumplir por ruido: el suelo sube a gu(7.2) para que la cota de 9 mm
    // se pase con margen.
    readonly property real diana: Math.max(units.gu(7.2),
        Screen.pixelDensity > 0 && Screen.devicePixelRatio > 0
            ? Math.round(9 * Screen.pixelDensity / Screen.devicePixelRatio) : 0)

    // Alto del cartón, disponible en el mismo turno en que se ponen los datos:
    // Main.qml lo necesita para encuadrar la trayectoria en el trozo de mapa que
    // NO tapa (si esperase al layout, el primer encuadre saldría bajo el cartón).
    readonly property real altura: caja.height

    signal iniciar()
    signal cerrar()

    // ── Lo que se lee ─────────────────────────────────────────────────────
    function duracionTexto(ms) {
        if (!ms || ms <= 0) return "0:00"
        var total = Math.round(ms / 1000)
        var h = Math.floor(total / 3600)
        var m = Math.floor((total % 3600) / 60)
        var s = total % 60
        var dd = ("0" + s).slice(-2)
        return h > 0 ? (h + ":" + ("0" + m).slice(-2) + ":" + dd)
                     : (m + ":" + dd)
    }
    function distanciaTexto(m) {
        if (!m || m <= 0) return "0 m"
        if (m < 1000) return Math.round(m) + " m"
        return (m / 1000).toFixed(2).replace(".", ",") + " km"
    }
    // La hora del Fichero viene en ISO UTC (`hora_inicio` del resumen). Se
    // enseña en la hora del teléfono; si el motor no la entiende, se enseña tal
    // cual en vez de inventarse una fecha.
    function fechaTexto(iso) {
        if (!iso) return "—"
        var d = new Date(iso)
        if (isNaN(d.getTime())) return iso
        return Qt.formatDateTime(d, "dd/MM/yyyy HH:mm:ss")
    }

    Rectangle {
        id: caja
        anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
        height: col.implicitHeight + units.gu(2.4)
        color: "#F20D0D1A"          // el mismo tono opaco que Ajustes
        border.color: "#37474F"
        border.width: 1
        radius: units.gu(1.2)

        // El cartón se come los toques: debajo está el mapa y un toque en el
        // cartón no debe arrastrarlo.
        MouseArea { anchors.fill: parent }

        Column {
            id: col
            anchors {
                left: parent.left; right: parent.right; bottom: parent.bottom
                margins: units.gu(1.6)
            }
            spacing: units.gu(0.5)

            Label {
                width: parent.width
                elide: Text.ElideRight
                text: carton.d.nombre ? carton.d.nombre : ""
                color: "#FFFFFF"
                font.pixelSize: ts(1.7)
                font.bold: true
            }

            // ── Rechazo: el aviso del lector con su «qué hacer», sin trazo ──
            Label {
                width: parent.width
                wrapMode: Text.WordWrap
                visible: carton.d.ok === false
                text: carton.d.error ? carton.d.error : ""
                color: "#EF5350"
                font.pixelSize: ts(1.4)
            }
            Label {
                width: parent.width
                wrapMode: Text.WordWrap
                visible: carton.d.ok === false
                text: carton.d.que_hacer
                      ? i18n.tr("Qué hacer:") + " " + carton.d.que_hacer : ""
                color: "#90A4AE"
                font.pixelSize: ts(1.3)
            }

            // ── Los datos del cartón ────────────────────────────────────────
            Label {
                width: parent.width
                wrapMode: Text.WordWrap
                visible: carton.d.ok === true
                text: i18n.tr("versión") + " "
                      + ((carton.d.version) ? carton.d.version : "—")
                      + " · " + i18n.tr("Duración") + " " + carton.duracionTexto(carton.d.duracion_ms)
                      + " · " + carton.distanciaTexto(carton.d.distancia_m)
                color: "#FFFFFF"
                font.pixelSize: ts(1.5)
                font.bold: true
            }
            Label {
                width: parent.width
                wrapMode: Text.WordWrap
                visible: carton.d.ok === true
                // `i18n.tr` de este motor es gettext: traduce la cadena y no
                // sustituye marcadores, así que los datos se concatenan.
                text: (carton.d.ticks_entregables || 0) + " " + i18n.tr("ticks")
                      + " · " + (carton.d.fix || 0) + " " + i18n.tr("con fix")
                      + " · " + (carton.d.sinfix || 0) + " " + i18n.tr("sin fix")
                color: "#CFD8DC"
                font.pixelSize: ts(1.35)
            }
            Label {
                width: parent.width
                wrapMode: Text.WordWrap
                visible: carton.d.ok === true
                text: (carton.d.huecos > 0
                       ? (carton.d.huecos + " " + i18n.tr("hueco(s) de cobertura · ")
                          + (carton.d.ticks_sinteticos || 0) + " "
                          + i18n.tr("ticks sintéticos al ritmo de") + " "
                          + (carton.d.intervalo_nominal_ms || 0) + " ms")
                       : i18n.tr("Sin huecos de cobertura"))
                color: carton.d.huecos > 0 ? "#FF8A80" : "#CFD8DC"
                font.pixelSize: ts(1.35)
            }
            Label {
                width: parent.width
                wrapMode: Text.WordWrap
                visible: carton.d.ok === true
                text: i18n.tr("Inicio") + " " + carton.fechaTexto(carton.d.hora_inicio)
                color: "#CFD8DC"
                font.pixelSize: ts(1.35)
            }
            Label {
                width: parent.width
                wrapMode: Text.WordWrap
                visible: carton.d.ok === true
                text: i18n.tr("Cian: trazo con fix · rojo discontinuo: sin cobertura · punto ámbar: posición retenida")
                color: "#90A4AE"
                font.pixelSize: ts(1.25)
            }
            // D2: con navegación en curso no se mueve la cámara. Se dice, porque
            // si no, «no ha encuadrado» parecería un fallo.
            Label {
                width: parent.width
                wrapMode: Text.WordWrap
                visible: carton.d.ok === true && carton.d.camaraQuieta === true
                text: i18n.tr("No he movido el mapa: estás navegando. El trazo va encima de la ruta.")
                color: "#FFD54F"
                font.pixelSize: ts(1.3)
            }
            Label {
                width: parent.width
                wrapMode: Text.WordWrap
                visible: carton.d.ok === true
                text: i18n.tr("Ver no reproduce: nada cargado en el feed. «Iniciar» lo abre de verdad.")
                color: "#90A4AE"
                font.pixelSize: ts(1.25)
            }
            Label {
                width: parent.width
                wrapMode: Text.WordWrap
                visible: carton.d.ok === true && carton.d.avisos_n > 0
                text: i18n.tr("El lector dio avisos al abrirlo:") + " " + (carton.d.avisos_n || 0)
                color: "#90A4AE"
                font.pixelSize: ts(1.25)
            }

            // ── Las dos salidas ─────────────────────────────────────────────
            Row {
                width: parent.width
                spacing: units.gu(1)
                topPadding: units.gu(0.6)

                Rectangle {
                    id: btnIniciar
                    width: (parent.width - parent.spacing) / 2
                    height: Math.max(carton.diana, txtIniciar.implicitHeight + units.gu(1.2))
                    radius: units.gu(0.6)
                    color: "#29B6F6"
                    visible: carton.d.ok === true
                    Label {
                        id: txtIniciar
                        anchors.centerIn: parent
                        text: i18n.tr("Iniciar")
                        color: "white"
                        font.pixelSize: ts(1.5)
                        font.bold: true
                    }
                    MouseArea { anchors.fill: parent; onClicked: carton.iniciar() }
                }

                Rectangle {
                    id: btnVolver
                    // Sin «Iniciar» (rechazo) «Volver» ocupa todo el ancho: la
                    // única salida no puede ser un botón a medias.
                    width: btnIniciar.visible ? btnIniciar.width : parent.width
                    height: Math.max(carton.diana, txtVolver.implicitHeight + units.gu(1.2))
                    radius: units.gu(0.6)
                    color: "transparent"
                    border.color: "#90A4AE"
                    border.width: units.gu(0.12)
                    Label {
                        id: txtVolver
                        anchors.centerIn: parent
                        text: i18n.tr("Volver")
                        color: "#CFD8DC"
                        font.pixelSize: ts(1.5)
                    }
                    MouseArea { anchors.fill: parent; onClicked: carton.cerrar() }
                }
            }
        }
    }
}
