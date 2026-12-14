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
