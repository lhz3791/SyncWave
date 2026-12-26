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
        for flag in ['--settings', '--history']:
            subprocess.run([exe, flag], env=env, timeout=6, check=True)
            time.sleep(0.2)
            assert windows() == 1

        def mouse(*args):
            return subprocess.check_output(['xdotool', *args], timeout=4, text=True)

        # Exercise the panel itself now that toggles and history are private.
        panel = mouse('search', '--onlyvisible', '--name', '^SyncWave$').strip()
        geometry = dict(
            line.split('=')
            for line in mouse('getwindowgeometry', '--shell', panel).splitlines()
        )
        mouse(
            'mousemove',
            '--window',
            panel,
            '208',
            str(int(geometry['HEIGHT']) - 78),
            'click',
            '1',
        )
        settings = Path(home, 'settings.json')
        wait_for(app, lambda: json.loads(settings.read_text())['notify_on_text'])
        assert json.loads(settings.read_text())['receive_limit_gb'] == 12
        mouse('mousemove', '--window', panel, '78', '104', 'click', '1')
        wait_for(app, lambda: windows() == 0)
        assert (
            subprocess.check_output(
                ['xclip', '-selection', 'clipboard', '-o'], timeout=2
            )
            == b'native-smoke'
        )

        sni.SecondaryActivate(90, 35)
        wait_for(app, lambda: windows() == 1)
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
