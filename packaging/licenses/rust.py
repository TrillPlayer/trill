"""Collect locked third-party licences and corresponding MPL sources, offline."""
from pathlib import Path
import json
import shutil
import subprocess
import sys
import tomllib

manifest, destination, *options = sys.argv[1:]
out = Path(destination)
out.mkdir(parents=True, exist_ok=True)
data = json.loads(subprocess.check_output([
    'cargo', 'metadata', '--format-version=1', '--locked', '--offline',
    '--manifest-path', manifest, *options,
]))
checksum = {(p['name'], p['version']):p.get('checksum','local')
            for p in tomllib.loads(Path(manifest).with_name('Cargo.lock').read_text())['package']}
selected = {n['id'] for n in data['resolve']['nodes']}
lines = ['Name\tVersion\tLicence\tSource archive SHA-256']
for pkg in data['packages']:
    if pkg['id'] not in selected or not pkg['source']:
        continue
    name, version = pkg['name'], pkg['version']
    license = pkg['license'] or pkg['license_file']
    if not license:
        raise ValueError(f'Check licence of {name}')
    source = Path(pkg['manifest_path']).parent
    dest = out / 'crates' / (name+'-'+version)
    dest.mkdir(parents=True, exist_ok=True)
    lines.append('\t'.join((name,version,license,checksum[name,version])))
    for f in source.iterdir():
        if f.name.upper().startswith(('LICENSE','LICENCE','COPYING','NOTICE','COPYRIGHT','UNLICENSE')):
            if f.is_file():
                shutil.copyfile(f, dest/f.name)
            elif f.is_dir():
                shutil.copytree(f, dest/f.name, dirs_exist_ok=True)
    if 'MPL-2.0' in license:
        archive = source.parents[2]/'cache'/source.parent.name/(source.name+'.crate')
        shutil.copyfile(archive, dest/archive.name)
(out/'DEPENDENCIES.tsv').write_text('\n'.join(lines)+'\n')
for path in Path(__file__).parent.glob('*-?.?'):
    shutil.copyfile(path, out / path.name)
