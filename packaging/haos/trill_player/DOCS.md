# Trill Player

Turn the speakers attached to your Home Assistant OS machine into a Trill
player. You need a running Trill server and an audio output that Home Assistant
can see. Your music stays on the server.

## Settings page

Open the app's **Web UI** (or turn on **Show in sidebar**) for a small
settings page. It scans your network for Trill servers, lists your switches
for the power switch and your audio outputs, and saves the main player's
settings and restarts the app. Extra players are still set on the
**Configuration** tab. The page is only reachable through Home Assistant.

## First listen

1. In the app's **Configuration**, set **Player name** to the name you want to see in Trill.
2. Under **Audio**, select the output connected to your speakers. Leave
   **Override audio output** and **Trill server** empty for now.
3. Save and start the app. In Trill, select the new player and play a track.
4. To control it from a dashboard, add the
   [Squeezebox integration](https://www.home-assistant.io/integrations/squeezebox/)
   once for your Trill server. If you already use it, look for the new
   `media_player` alongside your other players.

Restart this app after changing its configuration. Trill itself can stay running.

## Finding the server

By default each player connects to the first compatible server that answers
a LAN broadcast. Set **Trill server** if you have several servers, use a
different subnet, or discovery fails. Use a hostname or IPv4 address with an
optional SlimProto port. For example, a complete single-player configuration is

```yaml
name: Kitchen
server: "192.168.1.10:3483"
extra_players: []
```

Omit `server` for discovery. The default SlimProto port is 3483 (UDP discovery,
TCP control). Allow the player to reach Trill's HTTP streaming port too
(normally 9000). An HTTP URL or a relay address won't work as the override.

## More players on the same machine

Start once and look for **Available audio outputs** in the app log. Copy the
exact PulseAudio sink names. For example, with two USB devices, replace both
output names below with your own.

```yaml
name: Kitchen
sink: alsa_output.usb-Kitchen-00.analog-stereo
extra_players:
  - id: study
    name: Study speakers
    sink: alsa_output.usb-Study-00.analog-stereo
```

- The main player's `sink` overrides the Audio selector. Omit it to follow
  the selector. Choose a different output for each player, including the one
  selected in the UI. The app checks for duplicate explicit sink names.
- Each of up to seven extra players needs a unique permanent `id` (1–32
  lowercase letters, digits, underscores or hyphens). The main player owns
  `main`. Keep IDs when renaming, reordering or moving players to new outputs.
  Each ID corresponds to a generated player address in the app's persistent
  data. Include the app in backups and avoid running two copies of that data.
- Names can contain spaces and Unicode up to 63 UTF-8 bytes. Avoid a leading
  hyphen. A name saved on the server may take precedence.
- Players have independent queues. Group them in Trill for shared playback.

## Volume

Trill's volume sets the level of the player's own stream in Home Assistant's
audio service. The output's volume in Home Assistant applies on top, so leave
it at 100% and use Trill's. If you change the stream's own volume in Home
Assistant, Trill's next volume change replaces it.

## Switching an amplifier with the player

Set **Power switch** to a Home Assistant entity, such as `switch.amplifier`,
and the app turns it on when you switch the player on in Trill and off when
you switch the player off. It's set to match once when the player starts, too.
Each extra player can have its own `power_entity`:

```yaml
name: Kitchen
power_entity: switch.kitchen_amplifier
extra_players:
  - id: study
    name: Study speakers
    sink: alsa_output.usb-Study-00.analog-stereo
    power_entity: switch.study_amplifier
```

Switches, input booleans, lights, fans and media players can be used. A
failed switch shows as **Power on** or **Power off** in the app log.

## Troubleshooting

If the player is missing, check the app log for a configuration error or a
discovery message. Try a fixed server IP. If a player is silent, check its volume
and mute state, then compare the configured output with the current list in
the log. Reconnect missing devices and restart the app to refresh the list.
A player that exits is retried after five seconds.

Use on a trusted network. Discovery is unauthenticated. The app uses host
networking and the shared Home Assistant audio service. It does not need a
music share or direct sound device access. Its Home Assistant access is used
only to switch the power entities you set, and the players get it only when
one is set.
