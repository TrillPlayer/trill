# Trill

Trill is the product name. The server package and executable are `trill`
and the systemd unit is `trill.service`. Preserve existing server UUIDs
and support earlier data and configuration paths when upgrading.

Use the `branding/README.md` guide for the light and dark palettes and
assets. The browser app lives in `web/`, and `slimproto-player/` contains
the shared playback engine. See those directories for their build and
development instructions.

Keep deployment details, library data, and credentials out of source.
Use temporary test libraries and spare ports when testing changes.
