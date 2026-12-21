---
title: Classical music
description: Browse classical albums by composer, work and recording, with programme notes while they play.
---

Classical albums stay in **Music**, and they also get a **Classical** section
of their own. It appears in the sidebar, and in the tab bar on phones, once
the library has any classical albums.

## What counts as classical

An album is classical when at least half of its songs have a classical genre
(Classical, Modern Classical, Opera, Orchestral, Symphony, Baroque, Choral,
Chamber Music, Minimalism and similar) and Trill recognises the composer of at
least a third of them. A pop album with a stray "Opera" song, or one tagged
"Opera" throughout, stays out, as do crossover records such as chant covers of
pop songs. "Classic Rock", "Baroque Pop" and "Chamber Pop" don't count.

Admins can override this from an album's **⋯** menu: **Add to Classical**,
**Take out of Classical**, or **Let genres decide Classical** to undo either.

## Composers, works and recordings

The section leads with the composer and the work rather than the performer,
as classical apps such as Roon, Apple Music Classical and Lyrion do. It has
three tabs:

* **Discover** opens with **Play something new**, which plays a work you
  haven't played yet. Below it, **Composers** shows every composer as a bar
  across their lifetime, labelled by surname, over the Baroque, Classical,
  Romantic, Modern and Contemporary eras, so you can see who lived alongside
  whom. The darker the bar, the more of their music the library has; choose a
  bar to open the composer. **Works to try** offers a dozen works, ones you
  haven't played first, each playable in one tap; **Others** deals another
  set. **By form** jumps to the symphonies, concertos, sonatas, opera, choral,
  chamber, keyboard, dances and suites, or songs.
* **Works** lists every work in compact columns, grouped by composer in date
  order, with a filter box and the same form choices.
* **Albums** shows the classical albums with their covers.

* A **composer's page** lists their works. Each work shows every recording in
  the library, with its performers, its movements in order and a button
  that plays the whole work. Excerpts on best-of compilations appear here
  too, under the right composer.
* A **work's page** gathers its recordings across albums. Trill treats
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
Plugins**, "Classical work introductions") and are cached for six months.
