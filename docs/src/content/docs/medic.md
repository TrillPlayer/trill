---
title: Medic
description: Review new albums and fix music metadata in Trill.
---

Sign in as an administrator and open **Medic** above **Settings**. The badge counts open scan jobs, incoming items, inbox errors, edits that could not be written to files and library findings that need attention. A single album can have several findings. **Scan and fix** is the one list of jobs: changes proposed for each song, library findings such as missing artwork and genres, track order, damaged tags and duplicates, identification, and imports waiting for review. Each row has its own fix, and the chips along the top filter by kind. Medic doesn't convert audio formats; use an external tool for that.

## A first run

1. Choose **Options**. Decide whether to repair missing metadata, suggest genres per recording, analyse audio, run library checks or enrich incoming music. Save the options. Online requests and model downloads start disabled.
2. For analysis install a compatible ONNX Runtime CPU library on the server. Medic looks for `libonnxruntime.so.1` in the system library directories, including `/usr/lib`. Use version 1.22 or newer. Accept the model terms and choose **Save and download models**. Keep the data directory writable. The sandboxed worker checks the pinned SHA-256 of each model before inference. No audio leaves the server for analysis.
3. From an album menu choose **Scan and fix in Medic**, then **Start album scan** to try a single album. For the entire music collection choose **Medic → Scan and fix → Start scan**. The scan creates proposals. Look through their sources and the genres already on the recording. **Keep current** dismisses a proposal for that file revision. Conflicting evidence, uncertain order and proposed genre replacements require a decision.
4. **Use in Trill** applies a database layer, which works on a read-only library. It survives rescans while the path, size and modification time match. **Remove layer** drops it. Use **Write file** for one item or confirm **Write … files** for all ready and accepted proposals across the library. Album selection scopes the preview. The bulk buttons cover the whole queue.
5. Pause, close the page or restart the server. **Abandon** drops the songs a scan hasn't reached yet and keeps everything already found: reviews, ready changes, failures and approved writes. A song being analysed at that moment finishes and is discarded. In-flight files can finish. Pending work, provider delays, decisions and publication receipts live in `trill.db`. Resume with **Resume**. Retry failures after correcting the cause. For changed sources refresh the normal library inventory and preview again.

## What can change

Medic checks MusicBrainz IDs and can compare track names, credits, duration and release positions. A recording can occur twice on one release. Inconclusive matches stay open. A number at the start of a name is a hint. **Identify by audio** lets you audition alternatives. The optional automatic fingerprint step is for missing credits. Manual previews require approval for genre replacements. Blank genres can use recording votes or an audio prediction. A failed lookup never clears a genre.

Local analysis samples up to 36 seconds, normally in three windows. Trill implements the input features in Rust and runs Discogs EffNet and classification heads through ONNX Runtime. It preserves existing BPM, mood and identifiers. The worker uses no Essentia library. A recording too short to analyse can still have catalogue proposals.

**DJ** reads the indexed scores immediately. Seed a queue with a few songs and enable DJ. The last eight manual choices anchor the sound. Recent playback smooths transitions, and a new manual pick has extra weight. It keeps ten songs coming up. Removing a suggestion excludes that track, adds another in its place and discourages similar choices for the current queue. Clearing the queue resets feedback. Removed suggestions are kept in memory; the corrections made in the header’s DJ panel (pins, genres, energy) are saved with the queue. Explicit filters and all grouped players’ library restrictions still apply.

## Where an album's files are

On an album page administrators see a closed **Files** section under the credits. Open it to list each song's full path on the server; hover a path for the file size. Use it to spot a stray copy that forms its own album, then choose **Remove album…** from that album's menu. Removal moves the files to the removed-albums folder, from where they can be restored. Other users never see the section, and the server refuses paths to anyone but an administrator.

## Edits not in the files yet

Changes made in the album or book editor, new covers included, show in Trill at once. Trill then writes them into the files (or saves the cover in the album's folder) in the background, and picks up where it left off after a restart. If a file can't be written, because the disk is full, read-only or not connected for example, Trill keeps your changes and tries again, at least once an hour. The album's page and Medic say what went wrong. **Try again** retries straight away. **Discard changes** goes back to the details and cover in the files.

## Library checks

**Library checks** in **Options** has one switch per check, all on by default: missing covers, albums without a genre, music without album tags, damaged tags, songs in twice, unnumbered discs, track number clashes, audiobooks in Music, audiobooks without a year, bins inside the library, empty folders, lyrics files without songs, a nearly full disk, and imports waiting for review. A check that's off doesn't run and lists nothing. Each scan of the whole library or an album runs the checks that are on, and Trill runs them again after the library changes. Medic has a go first. A library scan looks up missing covers and saves any it finds as `cover.jpg` in the album folder. Each song whose album has unnumbered discs, but whose file name says which disc it is on ("CD2"), gets a disc number proposal for you to approve with the rest. Songs Medic can't read, and songs with no album tags, go to review. Whatever is left, such as a cover nobody has, stays on the **Scan and fix** list with its own fix. A cover you choose there, or one the artwork lookup finds, takes the album off the list straight away. Only things that need doing are listed. Jobs for songs whose files are gone (an album removed or moved, say) drop off the list by themselves.

## Incoming music

**Include new music** authorises Medic to write the enabled categories automatically, including genre replacements. It applies to inbox imports and new tracks copied directly into an established Music folder. The first inventory and rescans of existing files do not authorise writes. Manual previews retain their review controls. Direct copies use your configured write safety and speed. Inbox imports keep the original drop.

Enable automatic intake in Trill for the inbox workflow. Drop one release per folder into the configured music inbox. The default is `incoming` under the music root. Medic waits for the copy to settle, checks identity and order, then collects the enabled analysis and catalogue results. An album mapping needs one edition and a distinct position for every file. An unresolved destination or track order opens a review in **Scan and fix**. An optional provider failure leaves existing tags alone and lets independent analysis proceed. Confirm the details or fix the drop and retry. Existing catalogue plugins have their own settings. When a Classical library folder is set up, a release that is classical goes there instead of Music: at least half its songs have a classical genre and Trill knows the composer of at least a third, from a composer tag, the artist, the song title or an album named after them ("Handel's Messiah").

New imports use the existing private staging folder and original archive. Each staged song receives the approved tags in one save. Publication makes the album visible in the library and moves the original drop under `.trill-imported` in the inbox. The existing library backup switch does not disable this archive. Music and books have separate inboxes. Long files with audiobook markers in Music appear for review and are excluded from DJ and music repair.

## Storage and recovery

* The default keeps a hidden `.medic-*.bak` original beside each changed song. **Undo** restores it if the published file still matches. Budget for both copies. Keep a separate backup for storage failure. Pending undo records protect the original from subsequent bulk previews.
* Writes stage a sibling file, check the source again and publish by rename. **Tags** checks the staged metadata. **Tags and decoded audio** also decodes both copies for comparison. **None** skips readback. Turning off originals removes built-in undo. Shared files, ownership problems, unsupported formats and stale proposals are reported individually.
* For existing tracks Trill updates its own index and recognises its writes in the folder watcher. Interrupted replacements are reconciled by recorded file stamps. If the staged revision cannot be confirmed, inspect the original and backup before retrying.
* Concurrent jobs range from 1 to 16. One inference worker runs at a time. The copy speed target covers staged copies. Zero disables an application rate limit. Codec work, verification, normal scans and incoming imports can generate additional I/O. The status rate measures logical music bytes over the last minute. Server memory excludes child processes. Use system resource controls for hard limits.
* MusicBrainz requests share a paced budget with plugins. Lookups cache hits and misses, honour backoff and retain queued retries across restarts. Busy imports can wait in the inbox while other drops proceed. Repeated failures go to review.
