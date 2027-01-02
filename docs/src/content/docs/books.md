---
title: Books at bedtime
description: Keep audiobooks out of the music library and resume each listener’s story.
---

Give books their own directory. When starting Trill, supply both paths.

```sh
trill --music "$HOME/Music" --audiobooks "$HOME/Audiobooks"
```

Open **Audiobooks**, choose a book and select the bedroom player. Check the
listener before you start so Trill saves progress for the right person.
Set a sleep timer from **Sleep timer** on Now Playing or the moon button above
the queue: it fades the player out and switches it off after 15 to 90 minutes,
or at the end of the song or chapter, even with your phone closed. The next
evening, resume the book and replay the end of the previous chapter if you
need a reminder.

A book's page spreads its cover across the top, with the title, author,
narrators, how far you've got and **Play** or **Continue** over it. The ▾
beside that button holds the bedtime story, **Start over** and **Forget
progress**. Press and hold a book's cover (or right-click it) for a menu
that also has **Start over** and **Forget progress** once you've started it. On
a series, the menu is for the book you're up to. The synopsis and earlier
listening sessions sit beside the chapters on a wide screen, and above them on
a phone.

Now Playing shows the cover, the chapter you're in, the book and author, and
how long is left in the book. **Chapters** and **Queue** open beside it when
you want them; on a phone the cover shrinks beside the title to make room. A
book is one row in the queue, with what you've queued after it below.

![Audiobook with its chapters and playback progress](../../assets/book.webp)

## Bedtime story

From 7 pm, starting a book on a player begins a bedtime story: Trill replays
the last 20 minutes, plays on for 100 minutes, then fades out and switches
the player off.

Bedtime is personal. Each person sets it in **Settings → Preferences →
Bedtime**: when books become bedtime stories (or only when you choose
**Bedtime story**), how far back to go, how long to play, and when the
bedtime reminder appears. The settings of whoever is listening apply: the
person who started the story, or the player's **Usually listened to by**
person when it starts from the player itself.

Parental controls always win. If the player's rule set ends listening earlier
(the end of its listening window, its daily limit, or a stop timer a parent
set), the story stops then instead, and the start message says so. A story
started at 8:30 pm on a player that may play until 9 pm runs for 30 minutes,
not two hours.

### Finding your place

You rarely remember the last thing that played. When a bedtime story starts,
Now Playing first shows one bar of what played last time. It begins where you
last did something, such as resuming, skipping or extending bedtime, because
you were awake then, and ends where the story stopped. Volume changes and
switching off don't count. Thin lines mark the chapters.

The buttons under the bar play from 5, 10, 15 minutes and so on after you last
touched it. Press one, listen, and press a later or earlier one until you reach
something you remember. You can also drag along the bar, or step by 1 or 5
minutes. Then select **Sleep from here**: the full bedtime counts from that
point, within any parental limits. If you leave it playing for 5 minutes, that
counts as your choice and the usual controls come back.

If you tend to fall asleep after about the same time, find that place and
select **Start 10 min in every night**. Trill then starts there by itself. You
can change it in **Settings → Preferences → Bedtime → Start from**.

If the book finishes before the time is up, the player switches off when the
time ends, and the next story goes back from the end of the book in the same way.

Extending bedtime on the same night carries on where it stopped, without the
bar. If you start from when you fall asleep and it played on past that, it goes
back there instead.

### Bedtime mode

While a bedtime story runs on the player you've chosen, Trill shows only the
story: the cover, playback controls, chapters, sleep timer and volume. The
menus, search and player picker are hidden, and the screen is dark whatever
your theme. The top line says when the player switches off.

Bedtime mode stays on after the story ends, so the screen doesn't turn bright
in the night. It turns itself off at 6 am, even if a story is still playing,
and doesn't come on again before noon. To leave sooner, select **Exit**, which
takes you back to the page you were on. That doesn't stop the story, and this
device stays out of bedtime mode until you start or extend another one. In the
Android app, Back leaves Trill without ending bedtime mode.

In the player picker, players in a bedtime story, and players past their bedtime
or listening time, sit behind a divider such as **2 players in bedtime**.
Select the divider to show them. This stops a stray tap from switching one on,
grouping it or moving music to it. The player you are already on always stays in
view.

## Covers

An admin can change a book's or album's cover from its page: the cover
fills the header, so select **Change cover** at its top right. Then upload
an image or pick one found online. Trill saves it as
`cover.jpg` in the folder and keeps the one it replaced as
`cover.previous.jpg`, so you can put it back. When a folder has several
images with the same name, such as `cover.jpg` and `cover.png`, the newest
one is the cover.
