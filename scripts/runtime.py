#!/usr/bin/env python3
"""Extract official CPU binaries and data from a pinned wheel, without installing it."""
import argparse
import hashlib
import io
import json
import pathlib
import shutil
import urllib.request
import zipfile

VERSION = '2.0.1'
WHEELS = {
    'linux-amd64': ('manylinux_2_28_x86_64', 'fcd679b7a0c96fd3c76f417a00dfbf998758d9ea111354b85f90563f12f3c3d9'),
    'linux-arm64': ('manylinux_2_28_aarch64', '0342b5bb11134322873d29cf8ab0f118139b65dd06a362fc28c40d9a77aa3dc7'),
    'macos-arm64': ('macosx_11_0_arm64', '70d7bbab02e3ddc6d646acc1afeb31b5015ab15a8fbcc936f87f1574d814b8dc'),
}


def extract(platform, target):
    tag, digest = WHEELS[platform]
    with urllib.request.urlopen(f'https://pypi.org/pypi/neutts/{VERSION}/json', timeout=30) as resp:
        url, = [f['url'] for f in json.load(resp)['urls'] if tag in f['filename']]
    with urllib.request.urlopen(url, timeout=90) as resp:
        data = resp.read()
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError('unexpected NeuTTS wheel checksum')
    with zipfile.ZipFile(io.BytesIO(data)) as package:
        for item in package.infolist():
            name = item.filename
            if item.is_dir() or not name.startswith(('neutts/libneutts.', 'neutts/neutts-data/',
                                                    'neutts/voices/', f'neutts-{VERSION}.dist-info/licenses/')):
                continue
            path = target / name.split('/', 1)[1]
            path.parent.mkdir(parents=True, exist_ok=True)
            with package.open(item) as src, path.open('wb') as dst:
                shutil.copyfileobj(src, dst)
    for path in ['voices/voices.json', 'neutts-data/zh_g2p.bin', 'licenses/LICENSE',
                 'libneutts.dylib' if platform.startswith('macos') else 'libneutts.so']:
        if not (target / path).is_file():
            raise ValueError(f'missing {path}')
    print(f'NeuTTS {VERSION} {platform}: {target}')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('platform', choices=WHEELS)
    parser.add_argument('target', nargs='?', type=pathlib.Path, default=pathlib.Path('runtime'))
    args = parser.parse_args()
    extract(args.platform, args.target)
