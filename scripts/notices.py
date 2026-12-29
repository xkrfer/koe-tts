"""Ship the license texts for the exact Rust dependency versions in this build."""
import json
from pathlib import Path
import subprocess
import sys

meta = json.loads(subprocess.check_output([
    'cargo', 'metadata', '--locked', '--format-version', '1', '--filter-platform', sys.argv[1],
]))
for package in meta['packages']:
    if package['source'] is None:
        continue
    print(f"\n{package['name']} {package['version']} — {package['license']}\n")
    root = Path(package['manifest_path']).parent
    files = [p for p in root.iterdir() if p.is_file() and p.name.upper().startswith(('LICENSE', 'COPYING', 'NOTICE'))]
    if not files:
        raise RuntimeError(f"missing notices: {package['name']}")
    for path in sorted(files):
        print(path.read_text(encoding='utf-8'))
