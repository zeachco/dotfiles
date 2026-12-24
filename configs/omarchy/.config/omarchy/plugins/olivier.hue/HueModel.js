// Pure logic for the olivier.hue bar widget. HueWidget.qml imports this file
// as "HueModel.js"; the module.exports guard exists purely so a node test
// (tests/hue/hue_model.test.mjs) can load it -- Quickshell never sees it.

// Nerd Font glyphs the Omarchy bar font ships: md-lightbulb (at least one
// room on) and md-lightbulb-off (all rooms off), plus the accordion chevrons
// and refresh. The md- set lives past U+FFFF, so the escapes need braces.
var GLYPH_ON = "\u{F0335}";
var GLYPH_OFF = "\u{F0E4F}";
var GLYPH_REFRESH = "\u{F0450}";
var GLYPH_CHEVRON_RIGHT = "\u{F0142}";
var GLYPH_CHEVRON_DOWN = "\u{F0140}";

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
// text to such a component, so nothing markup-shaped can survive. Pinned by
// tests/hue/hue_model.test.mjs.
function plain(text) {
    var s = String(text === undefined || text === null ? "" : text);
    return s.replace(/<[^>]*>/g, "").replace(/[<>]/g, "");
}

// The scenes that belong to one room, in bridge order.
function scenesForRoom(scenes, roomName) {
    var out = [];
    if (!scenes || !roomName) return out;
    for (var i = 0; i < scenes.length; i++) {
        if (scenes[i] && scenes[i].room === roomName) out.push(scenes[i]);
    }
    return out;
}

// The last scene activated for one room. The pending room (set when the user
// taps a scene, before the collector's state file catches up) reads the
// optimistic map; every other room reads the state file. Both are keyed by
// room name.
function lastSceneFor(roomName, stateScenes, pendingRoom, optimisticScenes) {
    if (!roomName) return "";
    var key = String(roomName);
    if (pendingRoom && String(pendingRoom) === key) {
        return (optimisticScenes && optimisticScenes[key]) || "";
    }
    return (stateScenes && stateScenes[key]) || "";
}

if (typeof module !== "undefined" && module.exports) {
    module.exports = {
        GLYPH_ON: GLYPH_ON,
        GLYPH_OFF: GLYPH_OFF,
        GLYPH_REFRESH: GLYPH_REFRESH,
        GLYPH_CHEVRON_RIGHT: GLYPH_CHEVRON_RIGHT,
        GLYPH_CHEVRON_DOWN: GLYPH_CHEVRON_DOWN,
        anyRoomOn: anyRoomOn,
        plain: plain,
        scenesForRoom: scenesForRoom,
        lastSceneFor: lastSceneFor,
    };
}