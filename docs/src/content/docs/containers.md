---
title: Containers
description: Load a tagged Docker image and choose the right files for each service.
---

Download the Docker archive for your CPU and service from
[Releases](https://github.com/TrillPlayer/trill/releases). For example, on amd64:

```sh
docker load -i trill-0.1.2-docker-amd64.tar.gz
docker run --rm --network none trillplayer/trill:0.1.2 --version
```

## Choose the service

| Image | What it needs |
| --- | --- |
| `trillplayer/trill` | Read-only music and config, writable private state |
| `trillplayer/trill-player` | A shared audio socket or dedicated audio device |
| `trillplayer/trill-relay` | A read-only server registration file for remote access |

The [Compose examples](https://github.com/TrillPlayer/trill/tree/v0.1.2/packaging/docker)
separate the services. Copy `example.env` to `.env`, set paths and LAN address,
then use the loaded image tag. Give the server's mapped UID read access to
the library and write access only to the state directory.

:::caution[Media isolation]
The example requires Bubblewrap. Some Docker hosts block nested user
namespaces and Trill will refuse startup. Keep the isolation setting and
use the [native package](/docs/server/) if the check fails.
:::
