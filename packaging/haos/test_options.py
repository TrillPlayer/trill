"""Exercise the same parser used by the app before launching any rooms."""

import json
from pathlib import Path
import subprocess
import unittest


PARSER = Path(__file__).parent / "trill_player" / "players.jq"
STUDY = {"id": "room_2", "name": "Study", "sink": "alsa_output.usb-2.stereo"}


def parse(**changes):
    return subprocess.run(
        ["jq", "-ce", "-f", PARSER],
        input=json.dumps({"name": "Café & Bar", "extra_players": [], **changes}),
        text=True,
        capture_output=True,
    )


class Options(unittest.TestCase):
    def test_discovery_and_audio_selector(self):
        for options in ({}, {"server": "", "sink": ""}):
            result = parse(**options)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(json.loads(result.stdout), {
                "id": "main", "name": "Café & Bar", "server": "", "sink": "", "power_entity": "",
            })

    def test_explicit_outputs(self):
        for server in ("music.lan", "192.168.1.5:3483", "[::1]:65535"):
            result = parse(server=server, sink="kitchen", extra_players=[STUDY])
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual([json.loads(line) for line in result.stdout.splitlines()], [
                {"id": "main", "name": "Café & Bar", "sink": "kitchen", "power_entity": "", "server": server},
                {**STUDY, "power_entity": "", "server": server},
            ])

    def test_power_entities(self):
        result = parse(power_entity="switch.kitchen_amp", extra_players=[{**STUDY, "power_entity": "light.study"}])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([json.loads(line)["power_entity"] for line in result.stdout.splitlines()],
                         ["switch.kitchen_amp", "light.study"])

    def test_bad_settings_do_not_start_partial_group(self):
        cases = [{"server": value} for value in (
            "-s", "https://music", "music:0", "music:65536", "music:bad", "music\n",
        )]
        cases.extend({"name": value} for value in (
            "", "  ", "é" * 32, "one\ntwo", "--help", "bad\x00name",
        ))
        cases.extend({"extra_players": [{**STUDY, **value}]} for value in (
            {"id": "../room"}, {"id": "main"}, {"sink": ""}, {"sink": "--clock"},
            {"power_entity": "amplifier"}, {"power_entity": "switch.amp; reboot"}, {"power_entity": "script.x"},
        ))
        cases.extend({"power_entity": value} for value in ("--clock", "switch.", "Switch.Amp"))
        cases.extend([
            {"sink": STUDY["sink"], "extra_players": [STUDY]},
            {"extra_players": [STUDY, {**STUDY, "sink": "other"}]},
            {"extra_players": [dict(id=str(i), name=str(i), sink=str(i)) for i in range(8)]},
        ])
        for options in cases:
            with self.subTest(options=options):
                result = parse(**options)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")


if __name__ == "__main__":
    unittest.main()
