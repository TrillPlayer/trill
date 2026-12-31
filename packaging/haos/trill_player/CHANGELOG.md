# 0.1.13

- Play sounds from Trill's soundboard the moment they're pressed, over whatever is playing. Each press used to change to a new stream, which left about a third of a second of silence. Needs a Trill server newer than 0.1.16.

# 0.1.12

- Play short sounds, such as announcements, through to the end. Sound cards that take nearly 2 s of audio at once, as Raspberry Pi ones can, ran dry just after a start, and part of the sound was skipped or never played. The player now gathers 2.1 s before it starts.

# 0.1.11

- Volume changes, mute and Trill's fades are heard almost at once. They used to wait for the audio already queued, about three seconds on a Raspberry Pi sound card.
- The player now sets the volume of its own stream in Home Assistant's audio service, where it appears as Trill Player.

# 0.1.10

- Stay in sync in a group: the player now carries out Trill's corrections. Since 0.1.8 its longer buffer swallowed them, and the player could stay 400 ms or more out.
- Know the playing position within a few milliseconds from a second or two after a start. It was up to 0.75 s out for the first 15 to 20 seconds.

# 0.1.9

- A settings page (**Open web UI**, or **Trill Player** in the sidebar): pick the Trill server from the ones found on your network, name the player, and choose its power switch and audio output from lists. Saving restarts the app.

# 0.1.8

- Fix slippy playback on Raspberry Pi audio (Kitchen): the sound card takes about 0.9 s at a time, so the player now keeps 2 s queued and gathers 1 s before it starts. It ran dry eight times a second before, and the position in Trill stood still.

# 0.1.7

- Decode HE-AAC v1 and v2 too, so Trill sends those stations as they come instead of converting them.
- Fix playback running dry several times a second (slippy audiobooks): the player no longer asks Home Assistant's audio service to shrink the sound card's buffer, and keeps 750 ms of its own.

# 0.1.6

- New **Power switch** option: a Home Assistant switch (an amplifier, say) turns on and off with the player in Trill. Each extra player can have its own.
- BBC live radio now reaches the player as its own 320 kbit/s AAC (needs a Trill server from 15 December 2026 or later).

# 0.1.5

- Decode AAC-LC in the player, like Trill's phone and TV apps. Trill now sends M4A and M4B files as their own AAC instead of decoding them on the server, and lone players get internet radio as AAC.

# 0.1.4

- When playback runs dry, the log now says whether the player stalled or had no audio ready, to track down occasional slow playback.

# 0.1.3

- Fix playback through Home Assistant's audio service stuttering in tiny fragments at a fraction of normal speed: the player now keeps about half a second queued.
- Stay connected to Trill through short network or scheduling stalls.
- Log the audio buffer and any underruns.

# 0.1.2

- Include the LGPL player source archive in Git and the installed app.

# 0.1.1

- Ship dependency notices and Symphonia source with both players.
- Let Trill decode AAC on the server for this build.

# 0.1.0

- First experimental Home Assistant OS release for amd64 and aarch64.
- Play through the selected audio output or configure up to eight named rooms.
- Discover Trill on the LAN or specify a server and port.
- Keep player addresses when names and outputs change.
