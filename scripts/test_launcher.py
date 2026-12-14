"""P2: behavioural tests for the launcher, bridge wiring and entry point.

These tests never start Docker, never open a microphone and never touch
the internet. They drive the launcher's decision points with fakes so the
behaviour that used to be only *described* is now asserted:

* a second launcher reuses a live stack instead of starting a second
  microphone stream;
* the bridge starts only after `/api/ready` answers — a running container
  is not a ready service;
* a port owned by an unrelated process is reported, never "fixed" by
  killing it;
* the wake event the bridge receives is the event that opens the UI;
* the Windows entry point exists and routes both launchers.

Every path is redirected to a temporary `ULTRON_HOME`, so no user token,
lock or log is created.
"""

from __future__ import annotations

import asyncio
import os
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

SCRIPTS = Path(__file__).resolve().parent
PROJECT = SCRIPTS.parent
sys.path.insert(0, str(SCRIPTS))

from ultron_audio_bridge import AudioBridge, BridgeConfig  # noqa: E402
from ultron_client import ServiceError  # noqa: E402
from ultron_lock import LockError  # noqa: E402
from ultron_paths import launcher_lock_path  # noqa: E402


class TemporaryHome(unittest.TestCase):
    """Point every Ultron path at a throw-away directory."""

    def setUp(self) -> None:
        self._home = tempfile.TemporaryDirectory()
        self.addCleanup(self._home.cleanup)
        self._old = os.environ.get("ULTRON_HOME")
        os.environ["ULTRON_HOME"] = self._home.name

    def tearDown(self) -> None:
        if self._old is None:
            os.environ.pop("ULTRON_HOME", None)
        else:
            os.environ["ULTRON_HOME"] = self._old


class EntryPoint(unittest.TestCase):
    """The one-command entry point is real file-routing, not only prose."""

    def test_the_windows_entry_point_exists_and_routes_both_launchers(self) -> None:
        entry = PROJECT / "rusty-ultron.cmd"
        self.assertTrue(entry.is_file(), "the one-command entry point is missing")
        text = entry.read_text(encoding="utf-8")
        self.assertIn("scripts\\ultron_launcher.py", text)
        self.assertIn("scripts\\ultron_cli.py", text)
        # No generated unsigned shim: SAC blocks it.
        self.assertIn("py -3", text)

    def test_known_commands_are_exactly_the_cli_commands(self) -> None:
        entry = (PROJECT / "rusty-ultron.cmd").read_text(encoding="utf-8")
        advertised = entry.split("for %%N in (", 1)[1].split(")", 1)[0].split()
        self.assertEqual(
            set(advertised),
            {"status", "doctor", "stop", "search", "recall", "pipeline", "export"},
        )

    def test_the_bridge_entry_point_the_launcher_names_exists(self) -> None:
        from ultron_bridge_control import bridge_command

        command = bridge_command("h", 1, "t")
        script = Path(command[1])
        self.assertTrue(script.is_file(), f"the bridge process entry point {script} is missing")


class BridgeCommand(TemporaryHome):
    def test_the_ui_url_is_forwarded_so_wake_opens_the_browser(self) -> None:
        from ultron_bridge_control import bridge_command

        args = bridge_command("h", 1, "t", ui_url="http://127.0.0.1:1/")
        self.assertIn("--ui-url", args)
        self.assertNotIn("--no-browser", args)

    def test_without_a_ui_url_the_bridge_does_not_open_a_browser(self) -> None:
        from ultron_bridge_control import bridge_command

        args = bridge_command("h", 1, "t")
        self.assertIn("--no-browser", args)


class WakeOpensTheBrowser(TemporaryHome):
    def test_a_wake_event_calls_the_opener(self) -> None:
        picked = {"type": "wake"}
        opened = []
        bridge = AudioBridge(
            BridgeConfig(host="h", port=1, token="t", ui_url="http://ui/"),
            on_wake=lambda: opened.append(True),
            capture_factory=lambda cb: Mock(sample_rate=48_000),
        )
        asyncio.run(bridge._handle_event(picked))
        self.assertEqual(opened, [True])
        self.assertEqual(bridge.metrics.wakes, 1)

    def test_repeated_wakes_reuse_one_tab_inside_the_window(self) -> None:
        from ultron_bridge_control import BrowserOpener

        opener = BrowserOpener("http://ui/", reuse_seconds=10.0)
        with patch("ultron_bridge_control._open_url", return_value=True) as opened:
            self.assertTrue(opener.open())
            self.assertFalse(opener.open())
        self.assertEqual(opened.call_count, 1)

    def test_a_later_wake_may_open_again(self) -> None:
        from ultron_bridge_control import BrowserOpener

        opener = BrowserOpener("http://ui/", reuse_seconds=0.0)
        opener._opened = True
        opener._last_open = time.monotonic() - 1.0
        with patch("ultron_bridge_control._open_url", return_value=True) as opened:
            self.assertTrue(opener.open())
        self.assertEqual(opened.call_count, 1)


class BrowserSessionHandoff(TemporaryHome):
    def test_each_actual_open_mints_a_fresh_url_and_reused_tab_does_not(self) -> None:
        from ultron_bridge_control import BrowserOpener

        factory = Mock(side_effect=["http://127.0.0.1/#handoff=first", "http://127.0.0.1/#handoff=second"])
        opener = BrowserOpener("http://127.0.0.1/", url_factory=factory)
        with patch("ultron_bridge_control._open_url", return_value=True) as opened:
            self.assertTrue(opener.open())
            self.assertFalse(opener.open())
            self.assertTrue(opener.open(force=True))
        self.assertEqual(factory.call_count, 2)
        self.assertEqual([call.args[0] for call in opened.call_args_list],
                         ["http://127.0.0.1/#handoff=first", "http://127.0.0.1/#handoff=second"])

    def test_failed_browser_launch_can_be_retried_immediately(self) -> None:
        from ultron_bridge_control import BrowserOpener

        opener = BrowserOpener("http://127.0.0.1/")
        with patch("ultron_bridge_control._open_url", side_effect=[False, True]):
            self.assertFalse(opener.open())
            self.assertFalse(opener.opened)
            self.assertTrue(opener.open())


class PortConflict(TemporaryHome):
    def _launcher(self, **overrides):
        from ultron_launcher import Launcher, LauncherOptions

        return Launcher(LauncherOptions(quiet=True, **overrides))

    def test_a_port_owned_by_an_unrelated_process_is_reported_not_killed(self) -> None:
        from ultron_launcher import LauncherError

        launcher = self._launcher(port=43210)
        with patch("ultron_launcher.service_running", return_value=False), patch(
            "ultron_launcher.process_on_port", return_value=True
        ):
            self.assertEqual(launcher.check_port(), "other")

            with patch.object(launcher, "acquire_lock"), patch.object(
                launcher, "prepare_token", return_value="t"
            ), patch.object(launcher, "ensure_docker"), patch.object(
                launcher, "ensure_service_image"
            ):
                with self.assertRaises(LauncherError) as caught:
                    launcher.start()
        self.assertIn("already used", str(caught.exception))
        self.assertIn("does not stop unrelated processes", str(caught.exception))

    def test_an_existing_ultron_service_is_reused(self) -> None:
        launcher = self._launcher()
        with patch.object(launcher, "acquire_lock"), patch.object(
            launcher, "prepare_token", return_value="t"
        ), patch.object(launcher, "ensure_docker"), patch.object(
            launcher, "ensure_service_image"
        ), patch.object(launcher, "make_client"), patch(
            "ultron_launcher.service_running", return_value=True
        ), patch("ultron_launcher.up_server") as up, patch(
            "ultron_launcher.start_bridge"
        ) as start_bridge:
            launcher.start()
        self.assertTrue(launcher.reused)
        up.assert_not_called()
        start_bridge.assert_not_called()

    def test_a_live_launcher_lock_is_reused_without_second_capture(self) -> None:
        launcher = self._launcher()
        owner = Mock(known=True, pid=os.getpid())
        with patch("ultron_launcher.FileLock.acquire", side_effect=LockError("held")), patch(
            "ultron_launcher.read_owner", return_value=owner
        ), patch("ultron_launcher.owner_matches", return_value=True), patch.object(
            launcher, "make_client"
        ), patch.object(launcher, "prepare_token", return_value="t"):
            launcher.start()
        self.assertTrue(launcher.reused)

    def test_an_abandoned_launcher_lock_is_recovered_without_manual_cleanup(self) -> None:
        from ultron_launcher import Launcher, LauncherOptions

        launcher = Launcher(LauncherOptions(quiet=True))
        owner = Mock(known=True, pid=999_999, role="ultron-launcher")
        lock = Mock()
        with patch("ultron_launcher.FileLock", return_value=lock), patch(
            "ultron_launcher.read_owner", return_value=owner
        ), patch("ultron_launcher.owner_matches", return_value=False), patch.object(
            launcher, "prepare_token", return_value="t"
        ), patch.object(launcher, "ensure_docker"), patch.object(
            launcher, "ensure_service_image"
        ), patch.object(
            launcher, "make_client"
        ), patch("ultron_launcher.service_running", return_value=True):
            lock.acquire.side_effect = [LockError("held"), None]
            launcher.start()
        self.assertTrue(launcher.reused)
        self.assertEqual(lock.acquire.call_count, 2)
        self.assertTrue(launcher_lock_path().read_text(encoding="utf-8") == "")

    def test_an_unknown_lock_holder_is_never_overwritten(self) -> None:
        from ultron_launcher import LauncherError

        launcher = self._launcher()
        with patch("ultron_launcher.FileLock.acquire", side_effect=LockError("held")), patch(
            "ultron_launcher.read_owner", return_value=None
        ):
            with self.assertRaises(LauncherError) as caught:
                launcher.start()
        self.assertIn("could not be identified", str(caught.exception))

    def test_a_dead_launcher_metadata_file_is_replaced_through_an_exclusive_swap(self) -> None:
        from ultron_launcher import Launcher

        launcher = self._launcher()
        owner = Mock(known=True, pid=999_999, role="ultron-launcher")
        path = launcher_lock_path()
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text('{"dead": true}', encoding="utf-8")
        with patch("ultron_launcher.read_owner", return_value=owner), patch(
            "ultron_launcher.owner_matches", return_value=False
        ), patch("ultron_launcher.FileLock.acquire", side_effect=[LockError("held"), None]):
            self.assertTrue(launcher._reset_abandoned_lock(owner))
        self.assertEqual(path.read_text(encoding="utf-8"), "")
        self.assertFalse(path.with_name(path.name + ".recovery").exists())

    def test_a_conflicting_scratch_file_does_not_let_recovery_continue(self) -> None:
        launcher = self._launcher()
        owner = Mock(known=True, pid=999_999, role="ultron-launcher")
        path = launcher_lock_path()
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text('{"dead": true}', encoding="utf-8")
        scratch = path.with_name(path.name + ".recovery")
        scratch.write_text("another launcher is recovering", encoding="utf-8")
        with patch("ultron_launcher.owner_matches", return_value=False):
            self.assertFalse(launcher._reset_abandoned_lock(owner))
        self.assertEqual(path.read_text(encoding="utf-8"), '{"dead": true}')


class Readiness(TemporaryHome):
    def test_up_then_readiness_then_bridge_in_that_order(self) -> None:
        from ultron_launcher import Launcher, LauncherOptions

        order: list[str] = []

        def note(name):
            return lambda *args, **kwargs: order.append(name)

        launcher = Launcher(LauncherOptions(quiet=True, port=43211))
        ready = Mock()
        ready.get.return_value = {"status": "ready", "voice": {"ready": True}}

        with patch.object(launcher, "acquire_lock"), patch.object(
            launcher, "ensure_docker", side_effect=note("docker")
        ), patch.object(launcher, "ensure_service_image", side_effect=note("image")), patch(
            "ultron_launcher.wait_for_service",
            side_effect=lambda *a, **k: (order.append("container"), True)[1],
        ), patch("ultron_launcher.ServiceClient", return_value=ready), patch(
            "ultron_launcher.up_server", side_effect=note("up")
        ), patch("ultron_launcher.start_bridge", side_effect=note("bridge")), patch(
            "ultron_launcher.service_running", return_value=False
        ), patch(
            "ultron_launcher.process_on_port", return_value=False
        ), patch.object(
            launcher, "prepare_token", return_value="t"
        ), patch.object(launcher, "make_client"), patch.object(
            launcher, "check_bridge_dependencies"
        ):
            launcher.start()

        self.assertEqual(order, ["docker", "image", "up", "container", "bridge"])
        self.assertEqual(ready.get.call_count, 1)
        self.assertEqual(ready.get.call_args[0][0], "/api/ready")

    def test_the_bridge_is_not_started_when_readiness_never_answers(self) -> None:
        from ultron_launcher import Launcher, LauncherError, LauncherOptions

        launcher = Launcher(LauncherOptions(quiet=True, port=43212))
        failing = Mock()
        failing.get.side_effect = ServiceError("no answer")
        with patch("ultron_launcher.READY_TIMEOUT", 0.05), patch(
            "ultron_launcher.ServiceClient", return_value=failing
        ), patch("ultron_launcher.wait_for_service", return_value=True), patch(
            "ultron_launcher.up_server"
        ), patch("ultron_launcher.start_bridge") as start_bridge:
            with self.assertRaises(LauncherError) as caught:
                launcher.start_service()
        self.assertIn("/api/ready", str(caught.exception))
        start_bridge.assert_not_called()


class ImageName(TemporaryHome):
    """`config --images` lists one image per service; the runtime is last."""

    def test_the_runtime_image_is_the_server_entry_not_the_builder(self) -> None:
        from ultron_docker import image_name

        result = Mock(ok=True, stdout="ultron-build\nultron-server:local\n")
        with patch("ultron_docker.compose", return_value=result):
            self.assertEqual(image_name(), "ultron-server:local")

    def test_an_unreadable_compose_file_falls_back_to_the_project_name(self) -> None:
        from ultron_docker import image_name

        with patch("ultron_docker.compose", return_value=Mock(ok=False, stdout="")):
            self.assertTrue(image_name().endswith("-server"))


class Dependencies(TemporaryHome):
    """A missing import must name itself and the exact install command."""

    def test_missing_bridge_packages_are_named_before_spawning(self) -> None:
        import importlib.util

        from ultron_launcher import Launcher, LauncherError, LauncherOptions

        launcher = Launcher(LauncherOptions(quiet=True))
        real = importlib.util.find_spec
        with patch(
            "importlib.util.find_spec",
            side_effect=lambda name, *a, **k: None if name in {"sounddevice", "websockets"} else real(name, *a, **k),
        ):
            with self.assertRaises(LauncherError) as caught:
                launcher.check_bridge_dependencies()
        message = str(caught.exception)
        self.assertIn("sounddevice", message)
        self.assertIn("websockets", message)
        self.assertIn("pip install -r", message)

    def test_the_bridge_is_not_spawned_when_imports_are_missing(self) -> None:
        from ultron_launcher import Launcher, LauncherError, LauncherOptions

        launcher = Launcher(LauncherOptions(quiet=True, port=43213))
        with patch.object(launcher, "acquire_lock"), patch.object(
            launcher, "prepare_token", return_value="t"
        ), patch.object(launcher, "ensure_docker"), patch.object(
            launcher, "ensure_service_image"
        ), patch.object(launcher, "make_client"), patch(
            "ultron_launcher.process_on_port", return_value=False
        ), patch("ultron_launcher.service_running", return_value=False), patch.object(
            launcher, "start_service"
        ), patch.object(
            launcher, "check_bridge_dependencies", side_effect=LauncherError("no sounddevice")
        ), patch("ultron_launcher.start_bridge") as spawned:
            with self.assertRaises(LauncherError):
                launcher.start()
        spawned.assert_not_called()


if __name__ == "__main__":
    unittest.main()
