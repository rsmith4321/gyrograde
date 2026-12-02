// SPDX-License-Identifier: GPL-3.0-or-later
import QtQuick

CheckBox {
    id: control;
    checked: true;
    property var settingsStore;
    property string preferenceKey: "";
    property bool restoring: false;

    // Project/preset values apply to that export, not the default for new clips.
    // Keep checked-change persistence for mouse, Space and the shared Enter key.
    function restoreChecked(value: bool): void {
        const previous = restoring;
        restoring = true;
        try {
            checked = value;
        } finally {
            restoring = previous;
        }
    }

    onCheckedChanged: {
        if (!restoring && settingsStore && preferenceKey.length > 0) {
            settingsStore.setValue(preferenceKey, checked ? 1 : 0);
        }
    }
}
