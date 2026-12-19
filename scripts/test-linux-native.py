"""Run in an isolated Xvfb + D-Bus session; requires python3-dbus and python3-gi."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib


class Watcher(dbus.service.Object):
    sender = None

    @dbus.service.method('org.kde.StatusNotifierWatcher', in_signature='s',
                         out_signature='', sender_keyword='sender')
    def RegisterStatusNotifierItem(self, path, sender):
        assert path == '/StatusNotifierItem'
        self.sender = sender


def wait_for(app, condition):
    deadline = time.monotonic() + 8
    while not condition():
        assert app.poll() is None, 'SyncWave exited early'
        assert time.monotonic() < deadline, 'Timed out waiting for native UI'
        GLib.MainContext.default().iteration(False)
        time.sleep(.05)


def smoke(exe, home, language):
    DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()
    name = dbus.service.BusName('org.kde.StatusNotifierWatcher', bus, do_not_queue=True)
    watcher = Watcher(name, '/StatusNotifierWatcher')
    env = dict(os.environ, HOME=home, XDG_DATA_HOME=home + '/data',
               XDG_CONFIG_HOME=home + '/config', XDG_CACHE_HOME=home + '/cache',
               SYNCWAVE_HOME=home, SYNCWAVE_NO_MDNS='1', SYNCWAVE_PORT='0',
               GDK_BACKEND='x11', XDG_RUNTIME_DIR=home, GIO_USE_VFS='local')
    for key in ('WAYLAND_DISPLAY', 'SYNCWAVE_MULTI_INSTANCE', 'DATASHARE_MULTI_INSTANCE',
                'SYNCWAVE_E2E_INITIATE', 'SYNCWAVE_E2E_AUTOPAIR'):
        env.pop(key, None)
    # Force the opposite system locale to verify that the saved preference wins.
    env['LANGUAGE'] = 'en' if language == 'zh' else 'zh_CN'
    Path(home, 'settings.json').write_text(json.dumps({
        'tailscale_discovery': False, 'sync_enabled': False, 'language': language,
    }))
    app = subprocess.Popen([exe], env=env)
    try:
        wait_for(app, lambda: watcher.sender)
        item = bus.get_object(watcher.sender, '/StatusNotifierItem')
        props = dbus.Interface(item, 'org.freedesktop.DBus.Properties').GetAll('org.kde.StatusNotifierItem')
        assert props['Id'] == 'syncwave'
        assert props['Title'] == ('SyncWave 同频' if language == 'zh' else 'SyncWave')
        assert props['IconPixmap'][0][0] == 32
        menu = dbus.Interface(bus.get_object(watcher.sender, props['Menu']), 'com.canonical.dbusmenu')
        layout = menu.GetLayout(0, -1, [])
        labels = [str(x[1]['label']) for x in layout[1][2]]
        assert labels == (['历史', '设置', '退出'] if language == 'zh' else ['History', 'Settings', 'Quit'])

        def click(i):
            menu.Event(i, 'clicked', dbus.Int32(0, variant_level=1), 0)

        def visible(title):
            return title in subprocess.check_output(['xwininfo', '-root', '-tree']).decode()

        assert not visible(labels[0])
        subprocess.run(['xclip', '-selection', 'clipboard'], input=b'native-smoke',
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        index = Path(home, 'history/index.json')
        wait_for(app, lambda: index.exists() and json.loads(index.read_text()))
        assert json.loads(index.read_text())[0]['text'] == 'native-smoke'
        click(1)
        wait_for(app, lambda: visible(labels[0]))
        subprocess.run([exe, '--settings'], env=env, timeout=6, check=True)
        wait_for(app, lambda: visible(labels[1]))
        click(3)
        assert app.wait(timeout=5) == 0
    finally:
        watcher.remove_from_connection()
        if app.poll() is None:
            app.kill()
            app.wait()


if __name__ == '__main__':
    for language in ('zh', 'en'):
        with tempfile.TemporaryDirectory() as tmp:
            smoke(sys.argv[1], tmp, language)
