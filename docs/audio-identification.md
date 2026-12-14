# Identify a recording by audio

In **Medic → Scan and fix**, choose **Identify by audio** beside a missing album tag. For other recordings, open the album menu and choose **Identify by audio**. Use **Identify** for one file or **Identify all** for the folder's album. **Stop** finishes the current lookup and skips the rest.

An administrator can listen to a file in the browser, compare artists, durations and releases, and open each candidate on MusicBrainz. The audio score measures the fingerprint match. Different artist credits can share exactly the same score. The source count is the number of sources linking that recording to the fingerprint. Neither figure guarantees that the credit is correct.

Every track starts with **Keep current tags**. Choose the recording for each track you recognise, then **Save selected** and confirm. Trill updates the selected title and artist tags. Album, album artist, year and track number stay unchanged. The missing album issue remains until the album is tagged. A release in the results is a lead, since the same recording can appear on many albums.

## Server setup

Install Chromaprint's `fpcalc` at `/usr/bin/fpcalc` (the Debian package is `libchromaprint-tools`). Trill uses its local media worker to read up to 120 seconds. An explicit lookup or an enabled automatic Medic lookup sends a fingerprint and duration to AcoustID. Trill caches results for 30 days under `cache/acoustid` in its data directory. Routine library checks use the local index.

[Register an AcoustID application](https://acoustid.org/new-application) and create a file called `acoustid-keys` beside `trill.toml`. Set its permissions to 600. Trill reads this file on each uncached lookup, so changes take effect without restarting playback.

```ini
app=YOUR_APPLICATION_KEY
user=YOUR_PERSONAL_KEY
```

Alternatively, set `TRILL_ACOUSTID_APP_KEY` in the server environment. A distribution can alternatively supply `ACOUSTID_APP_KEY` through the existing build-keys file. Keep personal keys out of the build. Set `TRILL_ACOUSTID_USER_KEY` in the runtime environment for the [user key](https://acoustid.org/api-key) required from 1 January 2027. Restart the service after changing its environment.

The [AcoustID service guidelines](https://acoustid.org/webservice) cover non-commercial access and rate limits. Trill sends one request at a time, at most about two and a half a second, and backs off on HTTP 429 or AcoustID's rate-limit error.

Lookups work without a user key for now. If AcoustID doesn't recognise the configured user key, Trill looks the song up again without it and mentions the key only if the lookup still fails. A failed lookup says what AcoustID objected to: the application key, the user key, an unreadable fingerprint or too many requests. The server log records AcoustID's error code and message.

## Songs with no known album

For a group of unrelated songs, choose **File as singletons** in Missing album tags or the album menu. Confirming affects every file on that album. Trill clears the album title, track and disc numbers and totals, sets the album artist to Various Artists, and leaves song titles, artists, years and file locations alone.

Trill groups music with those tags across folders as **Singletons**. The name exists only in the library. Songs play in title order and have no displayed numbers. Giving a song its real album in a tag editor takes it out of this collection on the next scan.
