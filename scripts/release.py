#!/usr/bin/env python3
"""Create an offline release key or sign one clean GitHub release directory (OpenSSL 3)."""
import argparse
import base64
import hashlib
import json
import os
import re
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def openssl(*args):
    return subprocess.check_output(['openssl', *args])


def public_key(path):
    der = openssl('pkey', '-in', path, '-pubout', '-outform', 'DER')
    # SubjectPublicKeyInfo with id-Ed25519 and a 32-byte raw key.
    if len(der) != 44 or der[:12] != bytes.fromhex('302a300506032b6570032100'):
        raise SystemExit('Expected an Ed25519 release key')
    return base64.b64encode(der[12:]).decode('ascii')


def keygen(path):
    path = path.expanduser().resolve()
    if ROOT in path.parents:
        raise SystemExit('Keep the release key outside the repository')
    pem = openssl('genpkey', '-algorithm', 'ED25519')
    with os.fdopen(os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), 'wb') as f:
        f.write(pem)
    print('SYNCWAVE_UPDATE_PUBLIC_KEY=' + public_key(path))


def sign(folder):
    repo = os.environ['SYNCWAVE_UPDATE_REPO']
    if not re.fullmatch(r'[a-zA-Z0-9_-]+/[a-zA-Z0-9_.-]+', repo) or repo.split('/')[1] in {'.', '..'}:
        raise SystemExit('Expected owner/repository')
    cargo = (ROOT / 'src-tauri/Cargo.toml').read_text(encoding='utf-8')
    version = re.search(r'^version = "([^"]+)"', cargo, re.MULTILINE)[1]
    if not re.fullmatch(r'(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}', version):
        raise SystemExit('Only stable X.Y.Z versions can be published')
    if os.environ.get('GITHUB_REF_NAME', 'v' + version) != 'v' + version:
        raise SystemExit('Tag does not match Cargo.toml version')
    required = {f'syncwave_{version}_amd64.deb', f'syncwave-{version}-1.x86_64.rpm',
                f'SyncWave_{version}_x64-setup.exe', 'SyncWave_portable.exe'}
    mac = {f'SyncWave_{version}_{arch}.dmg' for arch in ('arm64', 'x86_64')}
    allowed = required | mac | {f'syncwave_{version}_arm64.deb', f'syncwave-{version}-1.aarch64.rpm'}
    names = {p.name for p in folder.iterdir()}
    skip_macos = os.environ.get('SYNCWAVE_SKIP_MACOS') == 'true'
    if not required <= names or not names <= allowed:
        raise SystemExit('Missing Linux or Windows packages or unexpected release files')
    if skip_macos and names & mac:
        raise SystemExit('Unexpected macOS package in a Linux and Windows release')
    if not skip_macos and not names & mac:
        raise SystemExit('Missing macOS package')
    files = {}
    for name in sorted(names):
        path = folder / name
        if path.is_symlink() or not path.is_file() or not 0 < path.stat().st_size <= 128 * 1024**2:
            raise SystemExit(f'Invalid package: {name}')
        files[name] = {'size': path.stat().st_size, 'sha256': hashlib.sha256(path.read_bytes()).hexdigest()}
    signed = json.dumps({'schema': 1, 'repository': repo, 'version': version, 'files': files},
                        sort_keys=True, separators=(',', ':'))
    with tempfile.TemporaryDirectory() as tmp:
        key = Path(tmp, 'key.pem')
        key.write_text(os.environ.pop('SYNCWAVE_UPDATE_PRIVATE_KEY').strip() + '\n', encoding='ascii')
        key.chmod(0o600)
        if public_key(key) != os.environ['SYNCWAVE_UPDATE_PUBLIC_KEY']:
            raise SystemExit('Signing key does not match embedded public key')
        payload = Path(tmp, 'manifest')
        payload.write_bytes(signed.encode('utf-8'))
        signature = openssl('pkeyutl', '-sign', '-rawin', '-inkey', key, '-in', payload)
    envelope = {'signed': signed, 'signature': base64.b64encode(signature).decode('ascii')}
    (folder / 'update.json').write_text(json.dumps(envelope) + '\n', encoding='utf-8')
    sums = [f"{v['sha256']}  {k}\n" for k, v in files.items()]
    sums.append(hashlib.sha256((folder / 'update.json').read_bytes()).hexdigest() + '  update.json\n')
    (folder / 'SHA256SUMS').write_bytes(''.join(sums).encode('ascii'))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=('keygen', 'sign'))
    parser.add_argument('path', type=Path, help='new private key path, or clean release folder')
    args = parser.parse_args()
    (keygen if args.action == 'keygen' else sign)(args.path)
