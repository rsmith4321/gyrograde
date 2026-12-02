// SPDX-License-Identifier: GPL-3.0-or-later
import QtQuick
import QtTest
import "../../src/ui/components" as App

TestCase {
    name: "GpuEncodingPreference"
    width: 440; height: 100
    visible: true
    when: windowShown
    property real dpiScale: 1
    property bool isMobile: false
    property color styleAccentColor: "#80bfff"
    property color styleTextColor: "white"
    property color styleTextColorOnAccent: "black"
    property color styleButtonColor: "#333333"
    property color stylePopupBorder: "#555555"
    property string styleFont: "Helvetica"
    property int codecIndex: 1

    QtObject {
        id: store
        property var values: ({})
        property int writes: 0
        function setValue(key, value) {
            values[key] = value;
            writes += 1;
        }
    }
    App.GpuEncodingCheckBox {
        id: control
        width: 400
        text: "Use GPU encoding"
        settingsStore: store
        preferenceKey: "exportGpu-" + codecIndex
    }
    function init() {
        control.restoreChecked(true);
        codecIndex = 1;
        store.values = {"exportGpu-0": 0, "exportGpu-1": 1};
        store.writes = 0;
    }
    function test_project_restores_software_without_changing_default() {
        control.restoreChecked(false);
        compare(control.checked, false, "project retains its own CPU export choice");
        compare(store.values["exportGpu-1"], 1, "new clips keep the GPU default");
        compare(store.writes, 0);
        control.restoreChecked(true);
        compare(store.writes, 0);
    }
    function test_codec_restoration_does_not_overwrite_either_preference() {
        codecIndex = 0;
        control.restoreChecked(false);
        codecIndex = 1;
        control.restoreChecked(true);
        compare(control.checked, true);
        compare(store.values["exportGpu-0"], 0);
        compare(store.values["exportGpu-1"], 1);
        compare(store.writes, 0);
    }
    function test_explicit_mouse_choice_is_remembered() {
        mouseClick(control, 10, control.height / 2);
        compare(control.checked, false);
        compare(store.values["exportGpu-1"], 0);
        compare(store.writes, 1);
        mouseClick(control, 10, control.height / 2);
        compare(control.checked, true);
        compare(store.values["exportGpu-1"], 1);
        compare(store.writes, 2);
    }
    function test_explicit_keyboard_choice_data() {
        return [{tag: "Space", key: Qt.Key_Space},
                {tag: "Enter", key: Qt.Key_Return}];
    }
    function test_explicit_keyboard_choice(data) {
        control.forceActiveFocus();
        keyClick(data.key);
        compare(control.checked, false);
        compare(store.values["exportGpu-1"], 0);
        compare(store.writes, 1);
    }
    function test_restore_keeps_existing_suppression() {
        control.restoring = true;
        control.restoreChecked(false);
        compare(control.restoring, true);
        compare(store.writes, 0);
        control.restoring = false;
    }
}
