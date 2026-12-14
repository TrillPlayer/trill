# Portable track analysis

Trill reads analysis supplied by taggers or [Medic](medic.md). Ordinary scans use the existing tags. Optional inference runs in a local worker. Music is indexed in `track_analysis` by numeric track ID, alongside the existing genre links. Scans clear missing properties. Missing analysis is valid.

## Tags

Use ID3 TXXX descriptions, Vorbis comment names or MP4 freeform atoms under `----:com.apple.iTunes:`. The custom names are case insensitive.

| Name | Meaning |
| --- | --- |
| TRILL_ID | Canonical UUID for this library item |
| TRILL_AUDIO_SHA256 | Optional SHA-256 of the codec name, a zero byte and the concatenated compressed audio packet payloads in demux order |
| TRILL_ANALYSIS | Analyser and model version |
| TRILL_ENERGY, TRILL_RELAXED, TRILL_AGGRESSIVE, TRILL_ACOUSTIC, TRILL_ELECTRONIC, TRILL_DANCEABLE, TRILL_INSTRUMENTAL, TRILL_HAPPY, TRILL_SAD, TRILL_BRIGHTNESS | Optional decimal scores from zero to one |
| TRILL_DYNAMICS_DB | Finite dynamic range estimate in dB |

Ordinary genre, mood and BPM tags remain independent. Moods are stored as a JSON array. BPM outside 1–500 is discarded. A tagger can omit the audio hash. Re-encoding usually changes the compressed audio. Preserve TRILL_ID and drop or recompute any old hash when transcoding. A normal Trill scan reads the declared hash without demuxing the entire library.

A move seen as a removal and addition in the same scan can retain the existing track ID, added date, play count and rating when the UUID has one unambiguous match and any hashes present on both sides agree. A copy cannot claim an ID still in use. The scanner does not rewrite duplicate UUIDs. Independently removed and later rediscovered files can still recover their embedded analysis. Path-based references elsewhere may still need updating.

## Optional local batch handoff

A trusted local tagger may maintain a SQLite `analysis.db` next to `trill.db`. Join the external analysis by UUID. Compare hashes when both are available. Keep this file with the data backup if the detailed scores and vectors are needed. Portable tags alone recover the compact fields.

The watcher opens this file read-only. It uses the following columns.

* `recordings` has a unique path, source_id, old_size, old_ns, uuid, nullable audio_hash, size, mtime_ns, status and receipt.
* `analysis` has the same uuid, model and features. Features is a JSON object with lowercase numeric names such as energy and dynamics_db. A writer can store extra model outputs and vectors here.
* The receipt is a JSON object containing moods as an array, bpm as a string or null, and genres as an array or null. Null genres preserves the existing links.
* File times are Unix nanoseconds. Commit the validated record with status ready before an atomic rename, then use written and finally done after observing the update. For UUID-only imports supply SQL NULL for audio_hash. Trill rejects malformed hashes.

Trill checks the new path, size and timestamp and the previous music track ID, path, size and timestamp. It updates matching tracks in a single transaction per watcher batch and invalidates cached views. Unmatched changes go through the ordinary watcher. An interrupted write that was already published can also be picked up by the incremental startup scan.
