import QtQuick
import Quickshell
import Quickshell.Io
import qs.Commons
import qs.Commons as Commons
import qs.Ui
import "HueModel.js" as HueModel

// Philips Hue in the bar: a light bulb that opens a card with an "All" row
// (every room at once, the Hue app's bridge room), the room list (on/off,
// brightness) and, under each room, its scenes ("profiles").
//
// Data flows through hue_data.py beside this file: it runs the openhue CLI
// with argument arrays and prints one compact JSON line. Commands go out via
// Quickshell.execDetached, also as argument arrays -- a bridge-supplied room
// or scene name is never interpolated into a shell string. All bridge text
// renders as plain text; HueModel.plain neutralizes markup before it reaches
// an Omarchy-owned component.
//
// The bulb shows as soon as openhue is installed (paired or not), so the
// widget is visible right after the installer runs; the card says how to pair
// when no bridge key exists yet.
BarWidget {
    id: root
    moduleName: "olivier.hue"

    Commons.Translations {
        id: strings
        directory: Qt.resolvedUrl("i18n")
    }

    property var state: ({ installed: false, configured: false })
    property bool popupOpen: false
    // Id of the room whose scene list is open (one at a time).
    property string expandedRoom: ""
    // Scenes activated recently, per room: {room name: scene name}. The
    // collector reads it from ~/.config/openhue/last-scene.json, which the
    // widget writes through Quickshell.execDetached after each activation.
    property var lastScenes: ({})
    property string pendingLastScene: ""

    readonly property bool installed: !!(state && state.installed)
    readonly property bool configured: !!(state && state.configured)
    readonly property var rooms: (state && state.rooms) || []
    readonly property var scenes: (state && state.scenes) || []
    readonly property string bridgeError: (state && state.error) || ""
    readonly property var stateLastScenes: (state && state.lastScenes) || {}
    // The "All" row covers every room, the way the bridge room does in the
    // Hue app: on when any room is on, brightness is the lit rooms' average.
    readonly property bool allOn: HueModel.anyRoomOn(root.rooms)
    readonly property var allBrightness: HueModel.allBrightness(root.rooms)

    visible: installed
    implicitWidth: vertical ? barSize : Style.bar.iconSlot
    implicitHeight: vertical ? Style.bar.iconSlot : barSize

    function close() { popupOpen = false }

    function refresh() {
        dataProcess.running = false
        dataProcess.running = true
    }

    // One openhue command, then a refetch once the bridge has applied it.
    function send(args) {
        Quickshell.execDetached(["openhue"].concat(args))
        afterSendTimer.restart()
    }

    function setRoomOn(room, on) {
        send(["set", "room", room.name, on ? "--on" : "--off"])
        patchRoom(room.id, { on: on })
    }

    function setRoomBrightness(room, value) {
        // openhue needs --on for a brightness change to take effect, even
        // when the room already is on.
        send(["set", "room", room.name, "--on", "--brightness", String(Math.round(value))])
        patchRoom(room.id, { on: true, brightness: Math.round(value) })
    }

    // Turn every room on or off in one go: openhue takes at most 10 rooms per
    // command, so the ids go out chunked (HueModel.allRoomsArgs). Rooms the
    // bridge already has in that state cost nothing extra.
    function setAllRooms(on) {
        var chunks = HueModel.allRoomsArgs(rooms, on)
        for (var i = 0; i < chunks.length; i++) send(chunks[i])
        var next = rooms.map(function(room) {
            // Optimistic: flip every switch now, let the refetch confirm.
            return Object.assign({}, room, { on: on })
        })
        state = Object.assign({}, state, { rooms: next })
    }

    // Set every room to the same level: --on goes with the level, as openhue
    // needs it for a brightness change, so the whole house lights up.
    function setAllBrightness(value) {
        var level = Math.round(value)
        var chunks = HueModel.allRoomsArgs(rooms, true, level)
        for (var i = 0; i < chunks.length; i++) send(chunks[i])
        var next = rooms.map(function(room) {
            return Object.assign({}, room, { on: true, brightness: level })
        })
        state = Object.assign({}, state, { rooms: next })
    }

    function activateScene(scene) {
        var args = ["set", "scene", scene.name]
        if (scene.room) args = args.concat(["-r", scene.room])
        send(args)
        // Highlight it now; the refetch reads the collector's state file,
        // and the pending marker retires once that file has the entry.
        if (scene.room) {
            pendingLastScene = String(scene.room)
            var next = Object.assign({}, lastScenes)
            next[pendingLastScene] = String(scene.name)
            lastScenes = next
            // A scene lights the room up: flip the room's switch on now, so
            // the card never shows an "off" room that is really lit. The
            // refetch confirms.
            for (var i = 0; i < rooms.length; i++) {
                if (String(rooms[i].name) === String(scene.room)) {
                    patchRoom(rooms[i].id, { on: true })
                    break
                }
            }
        }
    }

    // The refetch after a scene activation carries the collector's state
    // file entry; once it does, the pending (optimistic) marker retires.
    function settlePendingHighlight() {
        if (pendingLastScene !== "" && stateLastScenes[pendingLastScene]) {
            pendingLastScene = ""
        }
    }

    function toggleRoomExpanded(roomId) {
        expandedRoom = String(expandedRoom) === String(roomId) ? "" : String(roomId)
    }

    // Optimistic local state: flip the row now, let the refetch confirm.
    function patchRoom(roomId, changes) {
        var next = rooms.slice()
        for (var i = 0; i < next.length; i++) {
            if (String(next[i].id) === String(roomId)) {
                next[i] = Object.assign({}, next[i], changes)
            }
        }
        state = Object.assign({}, state, { rooms: next })
    }

    Process {
        id: dataProcess
        command: ["python3", Qt.resolvedUrl("hue_data.py").toString().replace(/^file:\/\//, "")]
        running: true
        stdout: SplitParser {
            onRead: function(line) {
                var text = String(line).trim()
                if (text.charAt(0) !== "{") return
                try {
                    root.state = JSON.parse(text)
                    root.settlePendingHighlight()
                } catch (e) {
                    // Keep the last good state on a malformed line.
                }
            }
        }
    }

    Timer {
        id: afterSendTimer
        interval: 1200
        onTriggered: root.refresh()
    }

    // Only while the card is open: an idle widget starts no timers.
    Timer {
        id: openRefreshTimer
        interval: 30000
        repeat: true
        running: root.popupOpen
        onTriggered: root.refresh()
    }

    onPopupOpenChanged: if (popupOpen) root.refresh()

    WidgetButton {
        id: bulbButton
        anchors.fill: parent
        bar: root.bar
        text: HueModel.anyRoomOn(root.rooms) ? HueModel.GLYPH_ON : HueModel.GLYPH_OFF
        tooltipText: strings.t("tooltip")
        onPressed: function(mouseButton) {
            if (mouseButton === Qt.LeftButton) root.popupOpen = !root.popupOpen
        }
    }

    PopupCard {
        id: popup
        anchorItem: root
        owner: root
        bar: root.bar
        open: root.popupOpen
        padding: Style.space(10)
        contentWidth: popup.fittedContentWidth(Style.space(300))
        contentHeight: popup.fittedContentHeight(column.implicitHeight, Style.space(620))

        Column {
            id: column
            width: parent.width
            spacing: Style.space(8)

            // Header: title and a manual refresh.
            Item {
                width: column.width
                implicitHeight: Style.space(26)

                Text {
                    id: hueTitle
                    anchors.verticalCenter: parent.verticalCenter
                    anchors.left: parent.left
                    textFormat: Text.PlainText
                    text: strings.t("title")
                    color: Commons.Color.popups.text
                    font.family: Style.font.family
                    font.pixelSize: Style.font.subtitle
                    font.bold: true
                }

                Button {
                    id: refreshButton
                    anchors.verticalCenter: parent.verticalCenter
                    anchors.right: parent.right
                    iconText: HueModel.GLYPH_REFRESH
                    onClicked: root.refresh()
                }
            }

            // All rooms: the bridge room of the Hue app, one switch and one
            // brightness slider for the whole house. Shown once the bridge
            // answered with at least one room.
            Column {
                visible: root.configured && root.rooms.length > 0
                width: column.width
                spacing: Style.space(2)

                Item {
                    id: allHeader
                    width: column.width
                    implicitHeight: Style.space(26)

                    Text {
                        anchors.verticalCenter: parent.verticalCenter
                        anchors.left: parent.left
                        anchors.right: allSwitch.left
                        anchors.rightMargin: Style.space(8)
                        textFormat: Text.PlainText
                        text: strings.t("all")
                        color: Commons.Color.popups.text
                        font.family: Style.font.family
                        font.pixelSize: Style.font.bodySmall
                        font.bold: true
                        elide: Text.ElideRight
                    }

                    ToggleSwitch {
                        id: allSwitch
                        anchors.verticalCenter: parent.verticalCenter
                        anchors.right: parent.right
                        checked: root.allOn
                        onToggled: root.setAllRooms(!checked)
                    }
                }

                PanelSlider {
                    visible: root.allOn && root.allBrightness !== null
                    width: column.width
                    bar: root.bar
                    minimum: 0
                    maximum: 100
                    integer: true
                    step: 1
                    value: root.allBrightness === null ? 0 : root.allBrightness
                    onReleased: function(v) { root.setAllBrightness(v) }
                }
            }

            // Not paired yet (or openhue missing): say what to run.
            Text {
                visible: !root.configured
                textFormat: Text.PlainText
                width: column.width
                wrapMode: Text.WordWrap
                text: strings.t("not-configured")
                color: Commons.Color.popups.text
                font.family: Style.font.family
                font.pixelSize: Style.font.bodySmall
            }

            // --- rooms, each with its scenes under it when expanded ------------
            Text {
                visible: root.configured
                textFormat: Text.PlainText
                text: strings.t("rooms")
                color: Qt.darker(Commons.Color.popups.text, 1.3)
                font.family: Style.font.family
                font.pixelSize: Style.font.caption
            }

            Text {
                visible: root.configured && root.rooms.length === 0
                textFormat: Text.PlainText
                width: column.width
                wrapMode: Text.WordWrap
                text: root.bridgeError !== "" ? root.bridgeError : strings.t("no-rooms")
                color: Commons.Color.popups.text
                font.family: Style.font.family
                font.pixelSize: Style.font.bodySmall
            }

            Repeater {
                model: root.configured ? root.rooms : []

                delegate: Column {
                    id: roomBlock
                    required property var modelData
                    required property int index
                    readonly property var room: modelData
                    readonly property var roomScenes: HueModel.scenesForRoom(root.scenes, room.name)
                    readonly property bool expanded: String(root.expandedRoom) === String(room.id)
                    readonly property bool hasBrightness:
                        room.on === true &&
                        room.brightness !== null && room.brightness !== undefined
                    width: column.width
                    spacing: Style.space(2)

                    Item {
                        id: roomHeader
                        width: roomBlock.width
                        implicitHeight: Style.space(26)

                        // Clicking the name area opens the room's scene list.
                        // Sits below the controls in stacking order, so the
                        // toggle still gets its own clicks.
                        MouseArea {
                            id: expandArea
                            anchors.left: parent.left
                            anchors.right: powerSwitch.left
                            anchors.top: parent.top
                            anchors.bottom: parent.bottom
                            hoverEnabled: true
                            cursorShape: roomBlock.roomScenes.length > 0 ? Qt.PointingHandCursor : Qt.ArrowCursor
                            onClicked: root.toggleRoomExpanded(roomBlock.room.id)
                        }

                        Text {
                            id: chevron
                            anchors.verticalCenter: parent.verticalCenter
                            anchors.left: parent.left
                            width: Style.space(16)
                            horizontalAlignment: Text.AlignHCenter
                            visible: roomBlock.roomScenes.length > 0
                            text: roomBlock.expanded
                                ? HueModel.GLYPH_CHEVRON_DOWN
                                : HueModel.GLYPH_CHEVRON_RIGHT
                            color: Commons.Color.popups.text
                            font.family: Style.font.family
                            font.pixelSize: Style.font.caption
                            opacity: 0.7
                        }

                        Text {
                            id: roomName
                            anchors.verticalCenter: parent.verticalCenter
                            anchors.left: chevron.visible ? chevron.right : parent.left
                            anchors.right: powerSwitch.left
                            anchors.rightMargin: Style.space(8)
                            textFormat: Text.PlainText
                            text: HueModel.plain(roomBlock.room.name)
                            color: Commons.Color.popups.text
                            font.family: Style.font.family
                            font.pixelSize: Style.font.bodySmall
                            elide: Text.ElideRight
                        }

                        ToggleSwitch {
                            id: powerSwitch
                            anchors.verticalCenter: parent.verticalCenter
                            anchors.right: parent.right
                            checked: roomBlock.room.on === true
                            // The switch only announces the click; `checked` is
                            // still the bound (old) value here, so the target
                            // state is its opposite.
                            onToggled: root.setRoomOn(roomBlock.room, !checked)
                        }
                    }

                    // PanelSlider never assigns to `value` while dragging (it
                    // moves liveValue only), so the model binding above stays
                    // intact; the send happens once, on release.
                    PanelSlider {
                        id: brightnessSlider
                        visible: roomBlock.hasBrightness
                        width: roomBlock.width
                        bar: root.bar
                        minimum: 0
                        maximum: 100
                        integer: true
                        step: 1
                        value: roomBlock.room.brightness === null || roomBlock.room.brightness === undefined
                            ? 0
                            : roomBlock.room.brightness
                        onReleased: function(v) { root.setRoomBrightness(roomBlock.room, v) }
                    }

                    // The room's scenes ("profiles"): shown when expanded, one
                    // tap activates the scene in this room.
                    Flow {
                        visible: roomBlock.expanded && roomBlock.roomScenes.length > 0
                        width: roomBlock.width
                        spacing: Style.space(6)

                        Repeater {
                            model: roomBlock.expanded ? roomBlock.roomScenes : []

                            delegate: Button {
                                required property var modelData
                                text: HueModel.plain(modelData.name)
                                selected:
                                    String(modelData.name) ===
                                    String(
                                        HueModel.lastSceneFor(
                                            roomBlock.room.name,
                                            root.stateLastScenes,
                                            root.pendingLastScene,
                                            root.lastScenes,
                                        )
                                    )
                                onClicked: root.activateScene(modelData)
                            }
                        }
                    }
                }
            }

            // A bridge error alongside data: a thin note at the bottom.
            Text {
                visible: root.rooms.length > 0 && root.bridgeError !== ""
                textFormat: Text.PlainText
                width: column.width
                wrapMode: Text.WordWrap
                text: root.bridgeError
                color: Commons.Color.popups.text
                font.family: Style.font.family
                font.pixelSize: Style.font.caption
                opacity: 0.7
            }
        }
    }
}