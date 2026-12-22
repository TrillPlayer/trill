---
title: OpenSubsonic
description: Connect a music app to Trill and manage its access.
---

Use an OpenSubsonic or Subsonic music app to browse and play Trill's music
collection on your own device. Each app manages its own playback.

## Connect an app

1. Sign in to Trill as an admin. In **Settings → Devices**, select
   **Add device** under **OpenSubsonic**.
2. Name the device, choose an adult or admin listener and select
   **Create credentials**. Use a separate login for each device so you can
   tell them apart. Copy the details you need before closing the dialog.
3. In the app, select the Subsonic or OpenSubsonic server type. Enter
   Trill's base address on your network, including the port, for example
   `http://trill.local:9000`. Leave off `/rest` and `/ui`.
4. Use the API key if the app accepts one. Otherwise use the username and
   generated app password. Your Trill PIN is for signing into Trill only.
   Leave the dialog open to see confirmation when the app connects.

## Manage devices

Existing logins appear automatically. Trill records the app name, address
and last activity on the next authenticated request. Adults see their own
devices. Admins see all devices and their IP addresses. Last seen includes
background library updates. Artwork and progress appear when the app reports
playback.

Admins can select **Manage** to rename a device without changing its login
or **Revoke access** to prevent future requests. Changing someone's PIN or
role also revokes their app credentials. Files already downloaded stay on
the device.

Use a trusted network or HTTPS. Some apps put authentication parameters in
the URL, so keep query strings out of proxy logs. Back up `subsonic.key` in
Trill's data directory securely alongside the database if you want generated
app passwords to survive a restore.

## What the app can do

- Browse artists, albums, genres and songs, search the library, get cover
  art and read available lyrics. The library contains music only.
- Stream and download original files with byte ranges for seeking. Trill
  also supports MP3 conversion for streaming with a bitrate limit.
- Star songs and albums in your Trill favourites. Artist stars and ratings
  are personal to your OpenSubsonic account.
- Manage private music playlists. A playlist with missing tracks, URLs or
  non-music items is read-only. Only available music tracks are returned.
- Save a queue and position per listener, separate from the queues on your
  players. Submit plays to Trill's listening statistics.

When an app reports playback, signed-in adults can see it in the player
picker. The app controls playback. It can't join a sync group, control a
player or act as a jukebox. Fetching a stream alone never counts as a play.

## Scrobbling

Trill uses the listener assigned to the app when it receives a play.
[Connect your accounts](/docs/preferences/#scrobbling) in Preferences.
If the app also sends plays directly to the same service, turn off one of
the two connections to avoid duplicates. Downloading a file or reporting
only what is playing now won't add a song to your history.

## API details

Trill supports the music subset of Subsonic 1.16.1 with XML and JSON
responses. Both `/rest/ping` and `/rest/ping.view` work. The public
`/rest/getOpenSubsonicExtensions?f=json` endpoint lists supported extensions.
These include form POST, API keys, playback reports and song lyrics v1.
The legacy username methods accept a salted token, a plain app password or
a hex-encoded app password. Server administration, sharing, podcasts, video
and jukebox commands are unavailable through this API.

See the [OpenSubsonic API reference](https://opensubsonic.github.io/docs/api-reference/)
for parameter formats and error codes.

### List all songs

OpenSubsonic uses [search3](https://opensubsonic.github.io/docs/endpoints/search3/)
with an empty query to list the library. To fetch songs only, add your usual
authentication parameters to this request.

```http
GET /rest/search3.view?v=1.16.1&c=MyApp&f=json&query=&artistCount=0&albumCount=0&songCount=100&songOffset=0
```

Include `query=` as specified by OpenSubsonic. If an app drops empty
parameters, Trill also accepts `search3` with `songCount` and no `query`.
Read the songs from
`response["subsonic-response"].searchResult3.song` and increase `songOffset`
by the number returned until the array is empty. For a single song, use
`/rest/getSong.view` with its `id`.
