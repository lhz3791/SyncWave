"""Run in an isolated Xvfb + D-Bus session; requires python3-dbus, python3-gi, xclip and xdotool."""

import json
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib


class Watcher(dbus.service.Object):
    sender = None

    @dbus.service.method(
        'org.kde.StatusNotifierWatcher',
        in_signature='s',
        out_signature='',
        sender_keyword='sender',
    )
    def RegisterStatusNotifierItem(self, path, sender):
        assert path == '/StatusNotifierItem'
        self.sender = sender


def wait_for(app, condition):
    deadline = time.monotonic() + 8
    while not condition():
        assert app.poll() is None, 'SyncWave exited early'
        assert time.monotonic() < deadline, 'Timed out waiting for native UI'
        GLib.MainContext.default().iteration(False)
        time.sleep(0.05)


def smoke(exe, home, language):
    DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()
    name = dbus.service.BusName('org.kde.StatusNotifierWatcher', bus, do_not_queue=True)
    watcher = Watcher(name, '/StatusNotifierWatcher')
    env = dict(
        os.environ,
        HOME=home,
        XDG_DATA_HOME=home + '/data',
        XDG_CONFIG_HOME=home + '/config',
        XDG_CACHE_HOME=home + '/cache',
        SYNCWAVE_HOME=home,
        SYNCWAVE_NO_MDNS='1',
        SYNCWAVE_PORT='0',
        GDK_BACKEND='x11',
        GTK_THEME='Adwaita',
        GDK_SCALE='1',
        GDK_DPI_SCALE='1',
        XDG_CURRENT_DESKTOP='ubuntu:GNOME',
        XDG_RUNTIME_DIR=home,
        GIO_USE_VFS='local',
    )
    for key in (
        'WAYLAND_DISPLAY',
        'SYNCWAVE_MULTI_INSTANCE',
        'DATASHARE_MULTI_INSTANCE',
        'SYNCWAVE_E2E_INITIATE',
        'SYNCWAVE_E2E_AUTOPAIR',
    ):
        env.pop(key, None)
    # A legacy override must not win over the system language.
    env['LANGUAGE'] = {
        'zh': 'zh_CN:en',
        'en': 'en:zh_CN',
        'other': 'fr_FR',
        'unset': '',
    }[language]
    for key in ('LC_ALL', 'LC_MESSAGES', 'LANG'):
        env.pop(key, None)
    env['LANG'] = 'C.UTF-8'
    Path(home, 'settings.json').write_text(
        json.dumps(
            {
                'tailscale_discovery': False,
                'sync_enabled': False,
                'notify_on_text': False,
                'receive_limit_gb': 12,
                'language': 'en' if language == 'zh' else 'zh',
            }
        )
    )
    app = subprocess.Popen([exe], env=env)
    try:
        wait_for(app, lambda: watcher.sender)
        item = bus.get_object(watcher.sender, '/StatusNotifierItem')
        props = dbus.Interface(item, 'org.freedesktop.DBus.Properties').GetAll(
            'org.kde.StatusNotifierItem'
        )
        assert props['Id'] == 'syncwave'
        assert props['Title'] == ('SyncWave 同频' if language == 'zh' else 'SyncWave')
        assert props['Status'] == 'Active'
        assert isinstance(props['WindowId'], dbus.Int32) and props['WindowId'] == 0
        width, height, pixels = props['IconPixmap'][0]
        assert (width, height) == (32, 32)
        assert len(pixels) == width * height * 4 and any(pixels[::4])

        # GNOME may restart its tray watcher without restarting the app.
        sender = watcher.sender
        watcher.sender = None
        bus.release_name('org.kde.StatusNotifierWatcher')
        bus.request_name('org.kde.StatusNotifierWatcher')
        wait_for(app, lambda: watcher.sender == sender)
        assert (
            dbus.Interface(item, 'org.freedesktop.DBus.Properties').Get(
                'org.kde.StatusNotifierItem', 'Status'
            )
            == 'Active'
        )
        menu = dbus.Interface(
            bus.get_object(watcher.sender, props['Menu']), 'com.canonical.dbusmenu'
        )

        def entries():
            layout = menu.GetLayout(0, -1, [])
            return {str(x[1].get('label', '')): (int(x[0]), x[1]) for x in layout[1][2]}

        def click(i):
            menu.Event(i, 'clicked', dbus.Int32(0, variant_level=1), 0)

        def windows():
            tree = subprocess.check_output(['xwininfo', '-root', '-tree']).decode()
            # GTK also gives the tiny fallback context menu the application title.
            return sum(
                int(width) >= 300
                for width in re.findall(r'"SyncWave"[^\n]*? (\d+)x\d+\+', tree)
            )

        quit_label = '退出' if language == 'zh' else 'Quit'
        assert not props['ItemIsMenu']
        assert list(entries()) == [quit_label]
        quit_id = entries()[quit_label][0]
        menu.Event(quit_id, 'opened', dbus.Int32(0, variant_level=1), 0)
        assert windows() == 0

        # A separate bus client cannot trigger the tray host's Quit action.
        other = dbus.SessionBus(private=True)
        other.set_exit_on_disconnect(False)
        try:
            external = dbus.Interface(
                other.get_object(watcher.sender, props['Menu']),
                'com.canonical.dbusmenu',
            )
            external.Event(quit_id, 'clicked', dbus.Int32(0, variant_level=1), 0)
        finally:
            other.close()

        def put(value):
            subprocess.run(
                ['xclip', '-selection', 'clipboard'],
                input=value.encode(),
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                check=True,
            )
            index = Path(home, 'history', 'index.json')
            wait_for(app, lambda: index.exists() and value in index.read_text())

        put('native-smoke')
        put('second')
        assert list(entries()) == [quit_label]
        sni = dbus.Interface(item, 'org.kde.StatusNotifierItem')
        # Ubuntu AppIndicators sends Activate on double-click.
        sni.Activate(90, 35)
        wait_for(app, lambda: windows() == 1)

        def mouse(*args):
            return subprocess.check_output(['xdotool', *args], timeout=4, text=True)

        def window_geometry(window):
            geometry = dict(
                line.split('=')
                for line in mouse('getwindowgeometry', '--shell', window).splitlines()
            )
            return {key: int(value) for key, value in geometry.items()}

        def panel_geometry():
            # xwininfo can see the panel before GTK has mapped it.
            panel = mouse('search', '--sync', '--onlyvisible', '--name', '^SyncWave$').strip()
            return panel, window_geometry(panel)

        sw, sh = map(int, mouse('getdisplaygeometry').split())

        def assert_centered(geometry):
            assert abs(2 * geometry['X'] + geometry['WIDTH'] - sw) <= 1, geometry
            assert abs(2 * geometry['Y'] + geometry['HEIGHT'] - sh) <= 1, geometry

        panel, geometry = panel_geometry()
        assert_centered(geometry)
        for flag in ['--settings', '--history']:
            subprocess.run([exe, flag], env=env, timeout=6, check=True)
            time.sleep(0.2)
            assert windows() == 1

        # Moving the panel uses the top inset, leaving the search entry editable.
        def drag(y):
            mouse(
                'mousemove', '--window', panel, str(geometry['WIDTH'] // 2), str(y),
                'mousedown', '1', 'sleep', '0.1',
                'mousemove_relative', '48', '24', 'sleep', '0.1', 'mouseup', '1',
            )
            return window_geometry(panel)

        assert drag(28) == geometry
        # Leave focus under Xvfb's normal pointer policy. Forcing keyboard
        # focus here masks the temporary focus loss during a native move.
        mouse('mousemove', '--window', panel, str(geometry['WIDTH'] // 2), '6', 'mousedown', '1')
        try:
            time.sleep(0.2)
            assert windows() == 1, 'holding the drag handle closed the panel'
        finally:
            mouse('mouseup', '1')
        assert window_geometry(panel) == geometry
        moved = drag(6)
        assert moved['X'] == geometry['X'] + 48 and moved['Y'] == geometry['Y'] + 24, moved
        geometry = moved

        # The filter list should open below the trigger, even after selecting
        # an item halfway down the list. A combo box used to cover the trigger.
        def filter_popup():
            search = ('search', '--onlyvisible', '--name', '^SyncWave')
            for window in mouse(*search).splitlines():
                if window != panel:
                    try:
                        bounds = window_geometry(window)
                    except subprocess.CalledProcessError:
                        # Escape can destroy the popup between the two X11 requests.
                        if window in mouse(*search).splitlines():
                            raise
                        continue
                    if bounds['HEIGHT'] > 100:
                        return bounds
            return None

        def open_filter(x):
            mouse('mousemove', '--window', panel, str(x), '28', 'click', '1')
            wait_for(app, filter_popup)
            popup = filter_popup()
            assert popup['Y'] >= geometry['Y'] + 44, popup
            assert popup['X'] + popup['WIDTH'] <= geometry['X'] + geometry['WIDTH'], popup
            return popup

        first = open_filter(geometry['WIDTH'] - 40)
        # Links is the middle option. The two test entries are plain text.
        mouse(
            'mousemove',
            str(first['X'] + first['WIDTH'] // 2),
            str(first['Y'] + first['HEIGHT'] // 2),
            'click',
            '1',
        )
        wait_for(app, lambda: not filter_popup())
        wait_for(app, lambda: window_geometry(panel)['HEIGHT'] != geometry['HEIGHT'])
        # The popup's left edge must still be inside the trigger, not the search box.
        reopened = open_filter(first['X'] - geometry['X'] + 1)
        for key in ('X', 'Y', 'WIDTH'):
            assert reopened[key] == first[key], (first, reopened)
        mouse('key', 'Escape')
        wait_for(app, lambda: not filter_popup())
        # Dismissing the menu keeps the filter. Click the empty state's reset.
        assert window_geometry(panel)['HEIGHT'] != geometry['HEIGHT']
        mouse('mousemove', '--window', panel, str(geometry['WIDTH'] // 2), '146', 'click', '1')
        wait_for(app, lambda: window_geometry(panel)['HEIGHT'] == geometry['HEIGHT'])

        # Use the notification label so the click is independent of thumb animation.
        mouse(
            'mousemove',
            '--window',
            panel,
            str(geometry['WIDTH'] // 2 + 40),
            str(geometry['HEIGHT'] - 98),
            'click',
            '1',
        )
        settings = Path(home, 'settings.json')
        wait_for(app, lambda: json.loads(settings.read_text())['notify_on_text'])
        assert json.loads(settings.read_text())['receive_limit_gb'] == 12
        mouse('mousemove', '--window', panel, '78', '126', 'click', '1')
        wait_for(app, lambda: windows() == 0)
        assert (
            subprocess.check_output(
                ['xclip', '-selection', 'clipboard', '-o'], timeout=2
            )
            == b'native-smoke'
        )

        sni.SecondaryActivate(sw - 20, sh - 16)
        wait_for(app, lambda: windows() == 1)
        _, geometry = panel_geometry()
        assert_centered(geometry)
        sni.Activate(90, 35)
        wait_for(app, lambda: windows() == 0)
        sni.Activate(90, 35)
        wait_for(app, lambda: windows() == 1)
        sni.ContextMenu(90, 35)
        wait_for(app, lambda: windows() == 0)
        assert list(entries()) == [quit_label]
        click(quit_id)
        assert app.wait(timeout=5) == 0
    finally:
        watcher.remove_from_connection()
        if app.poll() is None:
            app.kill()
            app.wait()


if __name__ == '__main__':
    for language in ('zh', 'en', 'other', 'unset'):
        with tempfile.TemporaryDirectory() as tmp:
            smoke(sys.argv[1], tmp, language)
