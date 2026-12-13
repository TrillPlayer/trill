# The Medic: library care

Status: started 2026-12-07. Phase 1 is built: Settings → Library → Medic
(`src/medic.rs`) checks tags (MP3Gain APE miscounts), covers, genres, track
numbers, audiobook years, bins and empty folders inside the library, lyrics
without songs, disk space and imports waiting, with fixes for the safe ones.
The cover and genre lookups live in its cards. Files it has read are
remembered (`file_checks` in metadata.db), so later checks take under a
minute. The rest of this plan is still to do.

The goal is a server that looks after its own library. It finds problems in
the files, fixes the safe ones by itself and keeps a record, and brings the
rest to an admin in one place with a plain explanation and a one-click fix.
Tags and files stay the truth ("Tags are the truth"): every fix happens in
the files on disk, never as a scanner workaround.

## Already in place

- **Import:** drops in the configured inboxes (`/data/incoming/.music`,
  `/data/incoming/.audiobooks`) are researched, renamed, tagged and
  published, with the originals archived in `.trill-imported`. Import history
  goes into `album.nfo`, or `trill-imported.xml` when someone else's NFO is
  there.
- **Removal:** removed albums go to `deleted_albums_dir` with a map for
  putting them back.
- **Lookups:** covers, lyrics (with explicit marking), genres as suggestions,
  and introductions in NFOs.
- **Damaged tags:** an MP3Gain APE tag that miscounts its items is repaired
  when Trill writes to the file.
- **Audio compression** is available for individual albums and audiobooks.

### Reviewing large releases

In **Settings → Library → Medic**, choose **Review** beside an album or
audiobook. The list starts with the largest sets of flagged files. Each
size and average bitrate refers to those files only. **Keep original**
remembers the choice for that set across scans and restarts. Use **Review
again** under **Audio you chose to keep** to reconsider it. Changed files
can appear again.

The review estimates savings from indexed file sizes, durations, formats
and bitrates. No audio is read or encoded for the preview. MP3 estimates
use the target bitrate. FLAC ranges assume 25–50% savings on PCM music,
40–65% on PCM narration, 0–3% on existing FLAC and 0–5% on other lossless
files. Lossy files are excluded from FLAC savings. Actual results vary.

The check uses the library index. It lists releases with at least 20 MB
of qualifying files. For music it flags WAV and AIFF, lossless tracks at
1,200 kbps or above, lossless tracks at 400 kbps or more that use at least
85% of the raw PCM bitrate, and lossy tracks above 352 kbps. For audiobooks
the threshold is above 144 kbps. A high rate can be a deliberate choice.

Conversions run in Trill's sandboxed audio worker (MP3 also needs `lame`)
and need an admin's choice. Trill stages one release
at a time and verifies it before replacing any files.

* **FLAC** uses flacenc on flagged lossless files (in tests, about 15%
  smaller than `flac -8`). The source
  determines the bitrate. Trill keeps the sample rate and channels, checks
  the bit depth, and compares frame counts and SHA-256 hashes of the complete
  decoded audio as interleaved 64-bit little-endian floating-point PCM. A
  match verifies the conversion against your file. It cannot establish
  whether the original disc rip was accurate.
* **MP3** uses LAME at 320 kbps for music, 64 kbps mono at 24 kHz for
  narration, or 96 kbps at 32 kHz for productions with stereo sound. MP3
  discards detail. Trill checks both files decode to the end and their
  lengths agree within 100 ms. It also checks chapter titles and timings
  when the source has chapters (MP4 `chpl` or chapter tracks, ID3 `CHAP`,
  or `CHAPTERnnn` comments). Trill writes them into the new file as ID3
  `CHAP`/`CTOC` frames or `CHAPTERnnn` comments.

Only smaller outputs replace the source. Trill moves each original to
`library.deleted_albums_dir` with a `restore.json` map of paths and
verification results. The latest job is also visible in the Medic.
Allow room for the new files alongside the originals. Space is reclaimed
when the owner clears the archived copies. Keep them until you have
checked the result, especially format-specific tags and artwork.

## 1. A health check that runs by itself

A background job walks the library slowly, at low I/O priority, after each
scan and once a week. It records findings in `metadata.db` (`file_health`:
path, check, severity, detail, first seen, last seen, fixed). Each check is
small and independent.

**File integrity**

- **Tags can't be read or written.** Damaged ID3/APE tags: 66 files today in
  5 albums, 12 of them in `.Trash-1000`.
- **Audio that doesn't decode to the end.** Truncated downloads, or a stated
  duration far from the real one. This runs as a slower, sampled pass.
- **Zero-length or unreadable files,** and files the scanner skips.
- **Wrong extension for the contents,** for example an `.mp3` that is
  really AAC.

**Consistency within an album**

- Tracks that disagree on album, album artist, year or disc count. These
  albums split in two.
- Missing or duplicate track numbers, and gaps.
- Mixed formats or bitrates. This is informational only.
- Compilation flag set on some tracks but not others.

**Library-wide**

- **Possible duplicates:** the same album twice, or the same recording in
  two places (by AcoustID or MusicBrainz IDs when present, otherwise by
  duration and title).
- **Near-duplicate names:** artists or genres that differ only in spelling
  ("Hip Hop" / "Hip-Hop", "The Verve" / "Verve").
- **Missing information:** covers, genres (600 albums today), years
  (41 audiobooks today), lyrics, and book synopses or series.
- **Leftovers:** `.Trash-*` folders inside the library (51 MB now), empty
  folders, and stray sidecars whose audio is gone. `.to-be-deleted` is the
  owner's to empty: Trill never cleans it, and removed albums leave the
  database as soon as they're moved there.
- **Disk:** `/data` is 97% full. Warn early, and say what's reclaimable.

## 2. Automatic fixes, always recorded

These fixes are safe enough to do without asking. Each one is logged in the
audit log, and in `album.nfo` as an `<imported how="repaired">` entry, so it
can be undone.

- Repair miscounted APE tags. This already happens on write; it would also
  happen in the background.
- Remove empty folders, and `.lrc`/`.txt`/`.nfo` files whose audio has gone.
- Fetch missing covers when a provider gives a sure match. This is the
  existing `sure_match`.
- Re-read files whose modification time changed while a scan was running.

The first time each kind of fix runs, it runs as a dry run and an admin
approves it. Each one has its own switch in Settings. This respects "ask
before writing many files".

## 3. One place for everything else: Settings → Library → Health

This page brings together what's now spread across the Genres page, missing
art and intake reviews.

- **A summary at the top:** "All good", or "3 things need you", grouped by
  kind with counts.
- **One row per problem,** with a plain explanation, the affected albums, and
  the fix as a button: "Rewrite these tags cleanly", "Merge into one album",
  "Keep both", "Move to the bin", "Ignore". "Ignore" is remembered, so the
  row doesn't come back.
- **Batch actions** on a ticked selection, with a confirmation that says how
  many files change.
- **Long jobs** (genre lookup, re-tagging, decoding checks) are resumable and
  keep their state across restarts. They show progress, and anything already
  done is never lost. The genre lookup now works this way, and it becomes
  the model for the rest.
- **History:** what was fixed, when, by whom or automatically, with "Undo"
  where the originals or an NFO record allow it.

## 4. Undo and provenance

- **Before Trill rewrites tags in bulk,** it keeps a small tag snapshot
  (`tag_history`: path, time, old tags as JSON, reason) so a bad batch can be
  rolled back. This keeps tag values only, not the audio.
- **Import records** in `album.nfo` already list every original path. An
  "Undo this import" action could put the originals back from
  `.trill-imported` and remove the published copy.
- **Retention:** `.trill-imported` and the removed-albums folder keep items
  for a configurable time (TOML, for example `keep_originals_days = 90`),
  then are cleaned by the health job. Disk pressure is reported but never
  forces a deletion.

## 5. Settings placement

- **TOML:** paths, retention times, schedule and I/O limits.
- **Browser:** each automatic fix's switch, "Ignore" lists, and running a
  check now.

## Order of work

1. A `file_health` table, a check framework, and the first checks (tag read
   failures, album consistency, leftovers, disk). Health page, read-only.
2. Fix buttons and batch actions, the tag snapshot and undo.
3. Automatic fixes with their dry-run-first approval.
4. Duplicates and near-duplicate names, which need careful review UI.
5. Decode checks (slow, sampled), retention cleanup, and undoing an import.

## Questions for the owner

- Which automatic fixes are you happy with straight away? The empty folders
  and orphaned sidecars are the obvious ones.
- What retention period do you want for `.trill-imported` and removed
  albums?
- Should the `.Trash-1000` folder inside `/data/music` be emptied? It holds
  copies of earlier deletions.
