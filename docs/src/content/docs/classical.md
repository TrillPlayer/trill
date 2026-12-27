---
title: Classical music
description: Browse classical albums by composer, work and recording, with programme notes while they play.
---

Classical music is a library of its own, beside **Music** and
**Audiobooks**. It has its own folders (`classical_dirs` in `trill.toml`, or
**Classical folders** in **Settings → Library**) and its own **Classical**
section, which appears in the sidebar, and in the tab bar on phones, once the
library has any classical albums.

## Keeping classical and music apart

Everything in the classical folders is classical, and nothing else is: the
folder decides, not genres. Music browsing, music shuffles, Random albums and
mixes leave classical out. The DJ works in both, but stays on the side it
started: a classical seed only leads to more classical, and music only to
music. **More like this** works the same way.

**Christmas** is the exception: in season it gathers Christmas music from
both libraries, so a classical Christmas album shows with the rest, and its
mixes can play carols from either.

An artist's page and search still cover both, so a composer who also made
pop records, or a performer heard in both, keeps one page with everything.

To move an album from Music, an admin uses **Move to Classical…** in the
album's **⋯** menu. Trill moves the folder on disk (keeping its place below
the music folder, such as `Artist/Album`) and moves the album's rows with it,
so its songs keep their identity: plays, ratings, sound analysis for the DJ,
works and movements, and everything looked up about them. When every album in
an artist's folder moves, the artist folder goes whole, with its photo and
notes. The same command is `classical move album_id:1,2,3` for admin scripts.

New releases from the incoming folder (and the downloader) go straight to
Classical when they look classical; see
[Incoming music](../medic/#incoming-music) for the rule.

If a library folder is missing or empty when Trill scans (an unmounted disk,
say), Trill leaves its songs in the library until the folder is back rather
than forgetting them.

## Composers, works and recordings

The section leads with the composer and the work rather than the performer,
as classical apps such as Roon, Apple Music Classical and Lyrion do. It has
three tabs:

* **Discover** opens with **Play something new**, which plays a work you
  haven't played yet. **From your library** lists eight works to play next,
  best-known ones you haven't played first (**Others** deals another set).
  **Not in your library yet** suggests best-known works you don't have:
  first by composers you already have, then by others from the eras you
  listen to most. Where a plugin can find music you don't own, its buttons
  appear beside each one. **Composers** lists everyone by surname in columns
  by era, in bold those with 20 or more tracks in your library; choose an era
  to see its works.
  **By form** jumps to the symphonies, concertos, sonatas, opera, choral,
  chamber, orchestral, keyboard, dances and suites, songs or film music.
* **Works** lists every work in compact columns, grouped by composer in date
  order, with a filter box and choices of era and form. A star marks a
  composer's best-known works.
* **Performers** lists the orchestras, conductors, ensembles and soloists
  heard in the Classical library, most played first, then by how many
  recordings they're on, each with the composers they play most. A name
  opens the performer's artist page. Discover shows the top few under the
  composers.
* **Albums** shows the classical albums with their covers.

* A **composer's page** opens with their portrait across the page, then
  their **best-known works**, ticking the ones you have and offering ways
  to hear the rest. Below come their works in the library, one line each,
  grouped by form, including excerpts on best-of compilations.
* When a composer is also an artist in the library (Philip Glass credited as
  the artist on his albums, say), links to that artist open the composer's
  page, which also carries the artist page's top tracks (down the right on
  a wide screen), similar artists and every album they're on.
* **Top tracks**, on every artist and composer page, open on **Best known**:
  the works [Open Opus](https://openopus.org) marks as popular or essential
  for a composer, or the most-played songs of all time on
  [ListenBrainz](https://listenbrainz.org) for anyone else (that needs a free
  ListenBrainz token in **Settings → Plugins**). **Popular now** switches to this month's chart from Deezer,
  which favours whatever a film or advert has just made popular. A work on the
  chart that you have plays whole, every part in order, even when your copy
  names it differently ("Preludes, Op. 28" finds your Raindrop Prelude).
  Charts are fetched the first time you open an artist, which can take a few
  seconds. To have them ready, turn on **Look up top tracks ahead of time**
  in **Settings → Plugins**.
* A **work's page** opens under its composer's portrait and gathers its
  recordings across albums, with notes on the work beside them. Each has its
  performers, its movements in order and a button that plays the whole work. Trill treats
  "Symphony No.3 In E Flat Major, Op.55" and "Symphony 3" by the same composer
  as one work.
* On a classical album's page, each song shows its composer and work.

## Where the composer and work come from

Classical tags are often thin, so Trill looks in several places:

1. The composer tag. Trill recognises about 200 composers by any common
   spelling ("J.S. Bach", "Bach, Johann Sebastian", "Dvorak", "Чайковский").
2. A composer named at the start of the title, including titles damaged by
   ripping ("Satie_ Gymnopédie No. 1", "Božičević_ Spring Passes").
3. An artist or album artist who is a composer. Many Beethoven albums credit
   Beethoven as the artist.
4. The album's composer, when every other piece on it has the same one.

The work and movement come from the title ("Symphony No. 5: II. Andante"),
else the WORK and MOVEMENTNAME tags, else the album title when the song is
plainly a movement ("II. Molto vivace"). On a one-composer album where no song
names a work or movement, such as Glassworks, the album is the work and its
songs are the parts. A catalogue number in the title or the WORK tag ("BWV
1068") ties different spellings of a work together. Conductor, ORCHESTRA and PERFORMER
tags ("London Philharmonic Orchestra (orchestra)") become the performers.
Without them, the performers are the song's artists who aren't the composer.

Good tags still give the best results. Tag the composer in COMPOSER, the
performers in ARTIST, and the work in WORK.

## Programme notes

While a classical piece plays, Now Playing shows programme notes where lyrics
would go:

* the composer, dates, period and nationality
* the work, its catalogue number and its movements, with the current one
  highlighted
* who is playing, and how many other recordings of the work you have
* an introduction to the work from Wikipedia, and a short biography of the
  composer

The introductions come from the Wikipedia data provider (**Settings →
Plugins**, "Classical work introductions") and are kept for a year (shown at once, then refreshed in the background).
