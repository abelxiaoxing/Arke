#!/usr/bin/env python3
"""Exercise a real Arke and a GTK3 source/target on a NEW, isolated display and bus.

  python3 tools/linux-drag-check.py {x11,wayland} /path/to/arke NEW_EVIDENCE_DIR [--baseline]

Needs python3-gi, GTK3, dbus-run-session, a software GPU driver, fonts, and either
Xvfb + xdotool, or sway + grim (with its virtual-pointer protocol).
Run sway as a non-root user. --baseline expects NO outbound offer/drop, not a
successful export. Screenshots, real GTK events, URI bytes, copied files, and Arke's
own logs are retained. No use of the caller's desktop, clipboard, or Arke settings.
"""
import argparse
import contextlib
import hashlib
import json
import socket
import struct
from pathlib import Path
import select
import os
import subprocess as sp
import sys
import time
from urllib.parse import quote_from_bytes, unquote_to_bytes, urlsplit

MIME = 'text/uri-list'
OUT = os.fsdecode(b'out space-\xfe.txt')
IN = os.fsdecode(b'in space-\xff.txt')
ROW = (365, 138)
TARGET = (1300, 350)
PANE = (750, 280)
GAP = (1040, 350)


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def wait_for(f, what, seconds=9):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        result = f()
        if result:
            return result
        time.sleep(.12)
    raise RuntimeError('timed out: ' + what)


def uri(path):
    return 'file://' + quote_from_bytes(os.fsencode(path))


def digest(path):
    h = hashlib.sha256()
    with path.open('rb') as f:
        for chunk in iter(lambda: f.read(1 << 20), b''):
            h.update(chunk)
    return h.hexdigest()


def append(path, **items):
    with path.open('a') as out:
        print(json.dumps(items, sort_keys=True), file=out, flush=True)


def gtk_peer(root):
    import gi
    gi.require_version('Gtk', '3.0')
    gi.require_version('Gdk', '3.0')
    from gi.repository import Gdk, Gtk
    log = root / 'gtk.jsonl'
    target = Gtk.TargetEntry.new(MIME, Gtk.TargetFlags.OTHER_APP, 0)
    win = Gtk.Window(title='Arke drag peer')
    box = Gtk.EventBox()
    box.add(Gtk.Label(label='GTK3 file URI source / copy destination'))
    win.add(box)
    win.set_default_size(440, 500)
    box.drag_source_set(Gdk.ModifierType.BUTTON1_MASK, [target], Gdk.DragAction.COPY)
    box.drag_dest_set(Gtk.DestDefaults.ALL, [target], Gdk.DragAction.COPY)
    inside = False
    display = Gdk.Display.get_default().__gtype__.name

    def event(phase, ctx, **extra):
        # GTK3 labels its Wayland GdkDragProtocol "none". Keep that raw value
        # alongside the actual display; peer.log records wl_data_offer.receive etc.
        append(log, event=phase, display=display, gdk_protocol=ctx.get_protocol().value_nick,
               action=int(ctx.get_selected_action()), targets=[a.name() for a in ctx.list_targets()], **extra)

    def motion(widget, ctx, x, y, stamp):
        nonlocal inside
        if not inside:
            event('enter', ctx)
            inside = True
        return False  # GTK negotiates the action and requests data in its default handler.

    def leave(widget, ctx, stamp):
        nonlocal inside
        inside = False
        event('leave', ctx)

    def give(widget, ctx, data, info, stamp):
        payload = (uri(root / 'source' / IN) + '\r\n').encode('ascii')
        data.set(data.get_target(), 8, payload)
        event('send', ctx, payload=payload.decode('ascii'))

    def take(widget, ctx, x, y, data, info, stamp):
        payload = data.get_data() or b''
        # Only consume the known fixture! A text drop or a different file is not success.
        (root / 'received.uri-list').write_bytes(payload)
        event('receive', ctx, mime=data.get_data_type().name(), payload=payload.decode('ascii', 'backslashreplace'))
        urls = payload.decode('ascii').splitlines()
        if len(urls) == 1:
            u = urlsplit(urls[0]); path = Path(os.fsdecode(unquote_to_bytes(u.path)))
            if u.scheme == 'file' and not u.netloc and path == root / 'rows' / OUT:
                (root / 'received' / OUT).write_bytes(path.read_bytes())

    box.connect('drag-motion', motion)
    box.connect('drag-leave', leave)
    box.connect('drag-data-get', give)
    box.connect('drag-data-received', take)
    box.connect('drag-end', lambda w, c: event('end', c))
    win.connect('destroy', Gtk.main_quit)
    win.show_all()
    append(log, event='ready', display=Gdk.Display.get_default().__gtype__.name)
    Gtk.main()


class Pointer:
    """A persistent wlroots virtual pointer: a headless sway seat has no physical devices.

    Only creates an input device on our private compositor. The drag source, offer, seat
    serial, acceptance and drop are produced by the real clients and compositor.
    """
    def __init__(self, sock):
        self.sock = sock
        sock.connect(str(Path(os.environ['XDG_RUNTIME_DIR']) / os.environ['WAYLAND_DISPLAY']))
        self.send(1, 1, 2)  # wl_display.get_registry(new_id=2)
        self.send(1, 0, 3)  # sync; all registry globals precede callback.done
        interface = b'zwlr_virtual_pointer_manager_v1\0'
        manager = None
        while True:
            header = sock.recv(8, socket.MSG_WAITALL)
            require(len(header) == 8, 'Wayland registry closed')
            obj, word = struct.unpack('=II', header)
            body = sock.recv((word >> 16) - 8, socket.MSG_WAITALL)
            if obj == 3:
                break
            if obj == 2 and word & 0xffff == 0:
                name, length = struct.unpack_from('=II', body)
                if body[8:8+length] == interface:
                    manager = name
        require(manager is not None, 'sway lacks virtual-pointer protocol')
        binding = struct.pack('=II', manager, len(interface)) + interface.ljust((len(interface)+3) & ~3, b'\0') + struct.pack('=II', 1, 4)
        self.message(2, 0, binding)  # registry.bind(manager, version=1, new_id=4)
        self.send(4, 0, 0, 5)  # manager.create_virtual_pointer(default seat, new_id=5)

    def message(self, obj, opcode, body):
        self.sock.sendall(struct.pack('=II', obj, ((8+len(body)) << 16) | opcode) + body)

    def send(self, obj, opcode, *args):
        self.message(obj, opcode, struct.pack('='+'I'*len(args), *args))

    def input(self, opcode, *args):
        self.send(5, opcode, int(time.monotonic()*1000) & 0xffffffff, *args)
        self.send(5, 4)  # frame


class Display:
    def __init__(self, backend, root, stack):
        self.wayland = backend == 'wayland'
        self.root = root
        self.stack = stack
        if self.wayland:
            config = root / 'sway.conf'
            config.write_text('output * mode 1600x900 scale 1\nxwayland disable\ndefault_border none\n')
            os.environ.update(WLR_BACKENDS='headless', WLR_RENDERER='pixman', WLR_LIBINPUT_NO_DEVICES='1')
            self.process(['sway', '-c', config], 'sway')
            runtime = Path(os.environ['XDG_RUNTIME_DIR'])
            for var, pattern in [('SWAYSOCK', 'sway-ipc.*.sock'), ('WAYLAND_DISPLAY', 'wayland-*')]:
                p = wait_for(lambda: next((p for p in runtime.glob(pattern) if p.is_socket()), None), pattern)
                os.environ[var] = str(p) if var == 'SWAYSOCK' else p.name
            sock = stack.enter_context(socket.socket(socket.AF_UNIX, socket.SOCK_STREAM))
            sock.settimeout(3)
            self.pointer = Pointer(sock)
        else:
            r, w = os.pipe()
            try:
                self.process(['Xvfb', '-displayfd', str(w), '-noreset', '-screen', '0', '1600x900x24', '-nolisten', 'tcp'], 'Xvfb', pass_fds=(w,))
                os.close(w); w = -1
                require(select.select([r], [], [], 8)[0], 'Xvfb readiness')
                # Xorg can write the number and newline separately. Do not close its
                # pipe between writes: EPIPE makes the server abort.
                with os.fdopen(r, closefd=False) as ready:
                    n = ready.readline(32).strip()
                require(n.isdecimal(), 'Xvfb display number')
                os.environ['DISPLAY'] = ':' + n
            finally:
                os.close(r)
                if w >= 0:
                    os.close(w)
        os.environ['GDK_BACKEND'] = backend

    def process(self, argv, label, **kw):
        output = self.stack.enter_context((self.root / (label + '.log')).open('wb'))
        p = sp.Popen(argv, stdout=output, stderr=sp.STDOUT, **kw)
        def stop():
            if p.poll() is None:
                p.terminate()
                try:
                    p.wait(2)
                except sp.TimeoutExpired:
                    p.kill(); p.wait()
        self.stack.callback(stop)
        return p

    def cmd(self, *args, **kw):
        return sp.check_output(args, timeout=5, **kw)

    def sway(self, command):
        result = json.loads(self.cmd('swaymsg', '-r', command))
        require(all(r.get('success') for r in result), str(result))

    def place(self, pid, title, x, y, width, height):
        if self.wayland:
            wait_for(lambda: title in self.cmd('swaymsg', '-r', '-t', 'get_tree').decode(), title)
            # Arke applies its saved initial size after the first configure.
            time.sleep(.7)
            self.sway(f'[pid={pid}] fullscreen disable, floating enable, border none, resize set width {width} px height {height} px, move position {x} {y}, focus')
        else:
            def window():
                p = sp.run(['xdotool', 'search', '--onlyvisible', '--name', '^' + title + '$'], capture_output=True)
                return p.stdout.splitlines()[-1:] if p.returncode == 0 else None
            wid = wait_for(window, title)[0].decode()
            self.cmd('xdotool', 'windowsize', wid, str(width), str(height), 'windowmove', wid, str(x), str(y), 'windowraise', wid, 'windowfocus', wid)

    def move(self, point):
        x, y = point
        if self.wayland:
            self.pointer.input(1, x, y, 1600, 900)
        else:
            self.cmd('xdotool', 'mousemove', str(x), str(y))

    def button(self, down):
        if self.wayland:
            self.pointer.input(2, 0x110, int(down))  # BTN_LEFT
        else:
            self.cmd('xdotool', 'mousedown' if down else 'mouseup', '1')

    def click(self, point):
        self.move(point); self.button(True); time.sleep(.11); self.button(False); time.sleep(.2)

    @staticmethod
    def row_color(image):
        # Sample blank space in the row, away from text, border and mouse. Compare
        # before/after rather than pinning a theme colour. Screenshots show its name.
        import gi
        gi.require_version('GdkPixbuf', '2.0')
        from gi.repository import GdkPixbuf
        p = GdkPixbuf.Pixbuf.new_from_file(str(image))
        at = ROW[1]*p.get_rowstride() + 485*p.get_n_channels()
        return p.get_pixels()[at:at+3].hex()

    def shot(self, label):
        f = self.root / (label + '.png')
        if self.wayland:
            self.cmd('grim', str(f))
        else:
            import gi
            gi.require_version('Gdk', '3.0')
            from gi.repository import Gdk
            w = Gdk.get_default_root_window()
            Gdk.pixbuf_get_from_window(w, 0, 0, w.get_width(), w.get_height()).savev(str(f), 'png', [], [])
        return f

    def drag(self, start, route):
        self.move(start); self.button(True); time.sleep(.16)
        for end in route:
            # Give GPUI motion within the real row BEFORE crossing the window limit.
            for i in range(1, 9):
                self.move(tuple(round(a + (b-a)*i/8) for a,b in zip(start,end))); time.sleep(.035)
            time.sleep(.22); start = end



def run(args):
    root = args.evidence
    def events():
        log = root / 'gtk.jsonl'
        return [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []
    def result(check, **data):
        append(root / 'results.jsonl', check=check, **data)
        print(check, json.dumps(data, sort_keys=True), flush=True)
    rows = root / 'rows'
    for p in [rows, root/'source', root/'received']:
        p.mkdir()
    out = rows / OUT; inc = root/'source'/IN
    out.write_bytes(b'Arke outbound drag fixture\n'); inc.write_bytes(b'GTK inbound drag fixture\n')
    in_hash = digest(inc)
    with contextlib.ExitStack() as stack:
        d = Display(args.backend, root, stack)
        peer_env = os.environ.copy()
        if d.wayland:
            peer_env['WAYLAND_DEBUG'] = 'client'  # wl_data_offer/source traffic in peer.log
        peer = d.process([sys.executable, __file__, '--gtk-peer', root], 'peer', env=peer_env)
        wait_for(lambda: any(e['event'] == 'ready' for e in events()), 'GTK ready')
        d.place(peer.pid, 'Arke drag peer', 1080, 120, 440, 500)
        app = d.process([args.binary, rows], 'arke')
        d.place(app.pid, 'rows - Arke', 0, 0, 1000, 800)
        time.sleep(1.3)
        d.click((590,755))  # Skip setup in a fresh profile.
        d.move(PANE); time.sleep(.3); before = d.row_color(d.shot('00-unselected'))
        d.click(ROW); d.move(PANE); time.sleep(.35); selected = d.row_color(d.shot('01-selected'))
        backend = 'Wayland' if d.wayland else 'X11'
        logs = [root/'state'/'arke'/'arke.log', root/'arke.log']
        require(any(f'display backend: {backend}' in p.read_text(errors='replace') for p in logs if p.is_file()), 'Arke backend log')
        require(before != selected, 'click did not highlight real file row; inspect 00/01 screenshots')
        result('selected', backend=backend, row=ROW, file=uri(out), before_rgb=before, selected_rgb=selected, binary=str(args.binary), binary_sha256=digest(args.binary))
        # Leaving the only target and releasing on bare compositor/root background cancels.
        d.drag(ROW, [(405,138), TARGET, GAP]); d.button(False); time.sleep(.5)
        cancel_events = events()
        require(not any(e['event'] == 'receive' for e in cancel_events), 'cancel delivered a payload')
        if not args.baseline:
            require(any(e['event'] == 'enter' for e in cancel_events), 'cancel did not start a native drag')
        after = d.row_color(d.shot('02-after-cancel'))
        require(after == selected, 'cancel cleared the selected row')
        result('cancel', selection_rgb=after, offers=sum(e['event']=='enter' for e in cancel_events), received=0)
        # Reuse the same row without selecting a different file or restarting the app.
        d.drag(ROW, [(405,138), TARGET]); d.shot('03-over-target'); d.button(False); time.sleep(.7)
        drops = [e for e in events() if e['event'] == 'receive']
        copied = root/'received'/OUT
        if args.baseline:
            require(not drops and not copied.exists() and not any(e['event']=='enter' for e in events()), 'baseline unexpectedly offered files')
            result('baseline-no-export', row=ROW, target=TARGET, received=len(drops))
        else:
            require(len(drops) == 1 and copied.is_file() and digest(copied)==digest(out), 'GTK did not copy the selected file')
            require(drops[0]['mime']==MIME and drops[0]['action']==2, 'GTK did not negotiate URI-list COPY')
            require(drops[0]['payload'].splitlines() == [uri(out)], 'file URI was not properly escaped')
            result('outbound-after-cancel', row=ROW, target=TARGET, sha256=digest(copied), **drops[0])
        d.drag(TARGET, [(1340,350), PANE]); d.shot('04-over-arke'); d.button(False)
        try:
            wait_for(lambda: (rows/IN).is_file(), 'GTK file received by Arke')
        except RuntimeError:
            result('inbound-failed', expected=uri(rows/IN), actual=sorted(map(uri, rows.iterdir())))
            d.shot('05-inbound-failed')
            raise
        require(digest(rows/IN)==in_hash, 'inbound byte digest')
        sends = [e for e in events() if e['event']=='send']
        require(sends and inc.is_file() and digest(inc)==in_hash, 'GTK did not send data or source did not survive COPY')
        end = wait_for(lambda: next((e for e in events() if e['event']=='end'), None), 'GTK drag-end')
        require(end['action'] == 2, 'GTK source did not complete COPY')
        d.shot('05-inbound-result')
        result('inbound', source=TARGET, target=PANE, sha256=in_hash, destination=uri(rows/IN), completed_action='copy', **sends[-1])


def main():
    if sys.argv[1:2] == ['--gtk-peer']:
        gtk_peer(Path(sys.argv[2])); return
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('backend', choices=['x11','wayland']); parser.add_argument('binary', type=Path)
    parser.add_argument('evidence', type=Path); parser.add_argument('--baseline', action='store_true')
    parser.add_argument('--private', action='store_true', help=argparse.SUPPRESS)
    args = parser.parse_args(); args.binary = args.binary.resolve(strict=True); args.evidence = args.evidence.resolve()
    if args.private:
        run(args); return
    root = args.evidence; root.mkdir(mode=0o700, parents=True, exist_ok=False)
    # Whitelist rather than inheriting a host bus, display, portal, clipboard, or GPU overrides.
    env = dict(PATH=os.environ['PATH'], LANG='C.UTF-8', HOME=str(root/'home'), NO_AT_BRIDGE='1')
    for key, name in [('HOME','home'), ('XDG_RUNTIME_DIR','run'), ('XDG_CONFIG_HOME','config'), ('XDG_DATA_HOME','data'), ('XDG_STATE_HOME','state'), ('XDG_CACHE_HOME','cache')]:
        env[key] = str(root/name); (root/name).mkdir(mode=0o700)
    os.execvpe('dbus-run-session', ['dbus-run-session', '--', sys.executable, __file__, args.backend, str(args.binary), str(root), '--private'] + (['--baseline'] if args.baseline else []), env)


if __name__ == '__main__':
    main()
