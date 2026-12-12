"""Run with python3 scripts/test-restarts.py [path/to/trill]. Uses only isolated loopback players."""
import json
import socket
import struct
import subprocess
import sys
import tempfile
import time
import urllib.request
from contextlib import contextmanager
from pathlib import Path

TV = '02:00:00:00:01:aa'
RADIO = '02:00:00:00:01:bb'


def ports():
    with socket.socket() as http, socket.socket() as slim, socket.socket() as cli:
        for sock in (http, slim, cli):
            sock.bind(('127.0.0.1', 0))
        return [s.getsockname()[1] for s in (http, slim, cli)]


HTTP, SLIM, CLI = ports()


def rpc(player, *cmd):
    data = json.dumps(dict(id=1, method='slim.request', params=[player, cmd])).encode()
    with urllib.request.urlopen(f'http://127.0.0.1:{HTTP}/jsonrpc.js', data, timeout=3) as reply:
        result = json.load(reply)
        assert 'result' in result, (cmd, result)
        return result['result']


def wait(predicate):
    for _ in range(120):
        try:
            if predicate():
                return
        except OSError:
            pass
        time.sleep(.05)
    raise AssertionError('timed out waiting for server or player')


@contextmanager
def server(root):
    binary = sys.argv[1] if len(sys.argv) > 1 else 'target/debug/trill'
    with (root / 'test.log').open('a') as log:
        proc = subprocess.Popen([binary, '--config', root / 'config.toml', '--bind', '127.0.0.1',
                                 '-m', root / 'music', '-d', root / 'data', '--http-port', str(HTTP),
                                 '--slimproto-port', str(SLIM), '--cli-port', str(CLI), '-n', 'Restart test'],
                                stdout=log, stderr=log)
        try:
            wait(lambda: rpc('', 'albums', 0, 1).get('count'))
            yield
        finally:
            proc.terminate()
            assert proc.wait(timeout=10) == 0


def send(sock, op, body):
    sock.sendall(op + struct.pack('>I', len(body)) + body)


def connect(mac, session=0):
    body = bytearray(36)
    body[0] = 12 if mac == TV else 9
    body[2:8] = bytes.fromhex(mac.replace(':', ''))
    body.extend((f'Model=trill-player,TrillSession={session:016x},flc,pcm' if mac == TV else 'Model=baby,flc,pcm').encode())
    sock = socket.create_connection(('127.0.0.1', SLIM), timeout=3)
    send(sock, b'HELO', body)
    wait(lambda: any(p['playerid'] == mac for p in rpc('', 'players', 0, 10)['players_loop']))
    return sock


def frames(sock):
    def read(n):
        data = sock.recv(n, socket.MSG_WAITALL)
        assert len(data) == n
        return data
    while True:
        frame = read(int.from_bytes(read(2), 'big'))
        yield frame[:4], frame[4:]


def status():
    return rpc(TV, 'status', '-', 1)


def started(sock, seconds):
    for op, data in frames(sock):
        if op == b'strm' and data.startswith(b's'):
            break
    stat = bytearray(53)
    stat[:4] = b'STMs'
    struct.pack_into('>I', stat, 43, seconds * 1000)
    send(sock, b'STAT', stat)
    wait(lambda: status()['time'] >= seconds)


def expect(mode, seconds):
    s = status()
    assert s['mode'] == mode and abs(s['time'] - seconds) < 1, (s['mode'], s['time'], mode, seconds)


def exercise(root):
    with server(root):
        radio = connect(RADIO)
        rpc(RADIO, 'power', 0)
        album = rpc('', 'albums', 0, 1)['albums_loop'][0]['id']
        with connect(TV, 1) as tv:
            rpc(TV, 'playlistcontrol', 'cmd:load', 'album_id:' + str(album))
            started(tv, 17)
        wait(lambda: not status()['player_connected'])
        tv = connect(TV, 2)
        expect('play', 17)
        print('PASS replacement TV process continues at 17 seconds')
        started(tv, 4)
        wait(lambda: status()['time'] >= 21)
        rpc(TV, 'pause', 1)
        expect('pause', 21)
    radio.close()
    tv.close()
    with server(root):
        with connect(RADIO) as radio:
            for op, data in frames(radio):
                assert op != b'strm' or data.startswith(b't')
                assert op != b'aude' or data == b'\0\0'
                if op == b'strm':
                    break
            rpc(RADIO, 'mixer', 'volume', 15, 'seq_no:1')
            rpc(RADIO, 'power', 1, 'seq_no:2')
            s = rpc(RADIO, 'status')
            assert s['power'] == 0 and s['seq_no'] == 2 and s['mode'] == 'stop'
            rpc(RADIO, 'power', 1, 'seq_no:3')
            s = rpc(RADIO, 'status')
            assert s['power'] == 1 and s['mode'] == 'stop'
            print('PASS radio stays off after startup refresh and accepts the next intentional power command')
        with connect(TV, 3) as tv:
            expect('pause', 21)
            for op, data in frames(tv):
                if op == b'strm' and data.startswith(b's'):
                    assert data[1:2] == b'0'
                    break
        wait(lambda: not status()['player_connected'])
        tv = connect(TV, 4)
        expect('pause', 21)
        print('PASS paused across server and app restarts without auto-start')
        rpc(TV, 'play')
        started(tv, 5)
        wait(lambda: status()['time'] >= 26)
    tv.close()
    with server(root):
        with connect(TV, 5):
            expect('play', 26)
            print('PASS playing across server restart with cumulative seeks')
            rpc(TV, 'stop')
        wait(lambda: not status()['player_connected'])
        with connect(TV, 6) as tv:
            expect('stop', 0)
            rpc(TV, 'play')
            started(tv, 8)
            rpc(TV, 'power', 0)
        wait(lambda: not status()['player_connected'])
        with connect(TV, 7):
            expect('stop', 0)
            assert status()['power'] == 0
            rpc(TV, 'power', 1)
            expect('stop', 0)
            print('PASS stop, power off and power on never trigger resume')
            rpc(TV, 'play')
        wait(lambda: not status()['player_connected'])
        rpc(TV, 'stop')
        with connect(TV, 8) as tv:
            expect('stop', 0)
            rpc(TV, 'play')
            started(tv, 9)
            send(tv, b'NEND', b'')
            send(tv, b'BYE!', b'')
            wait(lambda: not status()['player_connected'])
        with connect(TV, 9):
            expect('stop', 0)
            print('PASS a stop while disconnected or a clean session end cancels recovery')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory(prefix='trill-restart-') as tmp:
        root = Path(tmp)
        (root / 'music').mkdir()
        (root / 'config.toml').write_text('[cast]\nenabled=false\n')
        subprocess.run(['ffmpeg', '-loglevel', 'error', '-f', 'lavfi', '-i', 'sine=duration=90',
                        '-ac', '2', '-metadata', 'album=Test', root / 'music/test.flac'], check=True)
        try:
            exercise(root)
        except Exception:
            print((root / 'test.log').read_text()[-1200:])
            raise
