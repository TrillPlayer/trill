"""Run with python3 scripts/test_deploy_playback.py. No live server required."""

import unittest
from unittest.mock import patch

from deploy_playback import playing


def snapshot(*rooms):
    return {
        "players_loop": [{"playerid": str(i), "name": name} for i, (name, _, _) in enumerate(rooms)],
        "picker_states": {
            str(i): {"mode": mode, "bedtime_in": timer}
            for i, (_, mode, timer) in enumerate(rooms)
        },
    }


class DeploymentPlayback(unittest.TestCase):
    @patch("deploy_playback.time.sleep")
    @patch("deploy_playback.rpc")
    def test_waits_for_playing_stories_only(self, rpc, sleep):
        # Neither player names nor timer truthiness identify a bedtime story.
        music = ("Bedroom", "play", None)
        paused = ("Reading room", "pause", 120)
        rpc.side_effect = [
            snapshot(music, paused, ("Spare room", "play", 0)),
            snapshot(music, paused),
        ]
        self.assertEqual(playing("test", True), [{"playerid": "0", "name": "Bedroom"}])
        sleep.assert_called_once()
        self.assertIn("picker:1", rpc.call_args.args[2])

    @patch("deploy_playback.rpc")
    def test_explicit_override(self, rpc):
        rpc.return_value = snapshot(("Reading room", "play", 60))
        self.assertEqual(len(playing("test", False)), 1)

    @patch("deploy_playback.rpc")
    def test_unknown_playback_is_not_idle(self, rpc):
        rpc.return_value = {"players_loop": []}
        with self.assertRaises(KeyError):
            playing("test", True)


if __name__ == "__main__":
    unittest.main()
