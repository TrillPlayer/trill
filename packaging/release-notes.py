"""Validate all draft downloads and produce the Markdown release notes."""
import json
from pathlib import Path
import re
import sys

tag, player = sys.argv[1:]
if not re.fullmatch(r'v[0-9]+\.[0-9]+\.[0-9]+', tag) or not re.fullmatch('[a-f0-9]{40}', player):
    sys.exit("Invalid version or player revision")
version = tag[1:]
names = ['trill', 'trill-player', 'trill-relay']
expected = {f'trill-{tag}-android.apk', f'trill-{tag}-android-foss.apk'}
for arch in ('amd64', 'arm64'):
    expected.add(f'trill-{version}-linux-{arch}.tar.gz')
    expected.update(f'{name}_{version}_{arch}.deb' for name in names)
release = json.load(sys.stdin)
if release['tag_name'] != tag or not release['draft']:
    sys.exit("Expected matching draft")
assets = release['assets']
actual = {a['name'] for a in assets}
if actual != expected or len(assets) != len(expected):
    sys.exit(f"Unexpected downloads or missing files: {actual ^ expected}")
for asset in assets:
    if asset['size'] <= 0 or not re.fullmatch('sha256:[0-9a-f]{64}', asset.get('digest') or ''):
        sys.exit('Missing size or checksum for ' + asset['name'])

# The curated notes for this tag come from the docs' What's new page.
page = (Path(__file__).resolve().parents[1] / 'docs/src/content/docs/releases.md').read_text()
section = re.search(rf'^## {re.escape(tag)}\n(.*?)(?=^## |\Z)', page, re.M | re.S)
if not section:
    sys.exit(f"Add a ## {tag} section to docs/src/content/docs/releases.md")
print(section.group(1).strip().replace('\n### ', '\n## ').replace('### ', '## ', 1) + '\n\n## Downloads\n')

print(f"""Testing build for Android and Linux.

- **Android** — for phones and TVs on ARMv7 and ARM64. `trill-{tag}-android.apk` includes Google Cast. `trill-{tag}-android-foss.apk` leaves out that proprietary library and is the version F-Droid builds. Either one updates the other. Builds through v0.1.3 used temporary keys. Switching keys requires a fresh install and clears local data.
- **Linux** — install individual Debian packages or download one tarball for your CPU with the server, player and relay.
- **Docker** — pull the image for each service you use. Docker selects amd64 or arm64.

```sh""")
for name in names:
    print(f'docker pull ghcr.io/trillplayer/{name}:{version}')
print(f"""```

GitHub provides the source archives below. For a complete build, also unpack the [pinned SlimProto player source](https://github.com/TrillPlayer/trill-slimproto-player/archive/{player}.tar.gz) into `slimproto-player/`, or clone the tag with `--recurse-submodules`.

<details>
<summary>SHA-256 checksums</summary>

```text""")
for asset in sorted(assets, key=lambda a: a['name']):
    print(asset['digest'][7:] + '  ' + asset['name'])
print('```\n\n</details>')
