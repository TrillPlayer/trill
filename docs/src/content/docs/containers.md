---
title: Containers
description: Pull a tagged Docker image and choose the right files for each service.
---

For releases after v0.1.3, copy the versioned image reference from
[the release notes](https://github.com/TrillPlayer/trill/releases). Docker
chooses amd64 or arm64 automatically. For private images, sign in with
`docker login ghcr.io` using a token with package read access.

```sh
docker pull "ghcr.io/trillplayer/trill:${VERSION:?Set VERSION to the numeric release version}"
docker run --rm --network none "ghcr.io/trillplayer/trill:$VERSION" --help
```

For v0.1.3 only, load the original archive with
`docker load -i trill-0.1.3-docker-amd64.tar.gz` (replace amd64 as needed).
That release uses local image names without the registry prefix.

## Choose the service

| Image | What it needs |
| --- | --- |
| `ghcr.io/trillplayer/trill` | Read-only music and config, writable private state |
| `ghcr.io/trillplayer/trill-player` | A shared audio socket or dedicated audio device |
| `ghcr.io/trillplayer/trill-relay` | A read-only server registration file for remote access |

The [Compose examples](https://github.com/TrillPlayer/trill/tree/main/packaging/docker)
separate the services. Copy `example.env` to `.env`, set paths and LAN address,
then set each image variable to its versioned reference. Give the server's mapped UID read access to
the library and write access only to the state directory.

:::caution[Media isolation]
The example requires Bubblewrap. Some Docker hosts block nested user
namespaces and Trill will refuse startup. Keep the isolation setting and
use the [native package](/docs/server/) if the check fails.
:::
