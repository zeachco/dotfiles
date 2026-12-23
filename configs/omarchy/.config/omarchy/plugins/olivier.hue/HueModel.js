// Pure logic for the olivier.hue bar widget. HueWidget.qml imports this file
// as "HueModel.js"; the module.exports guard exists purely so a node test
// (tests/hue/hue_model.test.mjs) can load it -- Quickshell never sees it.

// Nerd Font glyphs the Omarchy bar font ships: md-lightbulb (at least one
// room on) and md-lightbulb-off (all rooms off). The md- set lives past
// U+FFFF, so the escapes need braces.
var GLYPH_ON = "\u{F0335}";
var GLYPH_OFF = "\u{F0E4F}";
var GLYPH_REFRESH = "\u{F0450}";

// True when at least one room is on: drives the bar glyph.
function anyRoomOn(rooms) {
    if (!rooms || !rooms.length) return false;
    for (var i = 0; i < rooms.length; i++) {
        if (rooms[i] && rooms[i].on === true) return true;
    }
    return false;
}

// Omarchy-owned components (Button, PopupCard) render their text with a Text
// format the plugin cannot set, and bridge-supplied names are untrusted
// input: remove well-formed tags and stray angle brackets before handing the
// text to such a component, so nothing markup-shaped can survive. Pinned by tests/hue/hue_model.test.mjs.
function plain(text) {
    var s = String(text === undefined || text === null ? "" : text);
    return s.replace(/<[^>]*>/g, "").replace(/[<>]/g, "");
}

// A scene's label: its name, plus the room it belongs to when it has one.
function sceneLabel(scene) {
    if (!scene) return "";
    var name = plain(scene.name);
    if (!scene.room) return name;
    return name + " \u00b7 " + plain(scene.room);
}

if (typeof module !== "undefined" && module.exports) {
    module.exports = {
        GLYPH_ON: GLYPH_ON,
        GLYPH_OFF: GLYPH_OFF,
        GLYPH_REFRESH: GLYPH_REFRESH,
        anyRoomOn: anyRoomOn,
        plain: plain,
        sceneLabel: sceneLabel,
    };
}