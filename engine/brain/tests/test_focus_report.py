"""Return right after typing waits for the client's focus report, then is checked with it."""

import asyncio
import time
from types import SimpleNamespace as NS

from freefall.commands import parse_line
from freefall.decide.local import LocalDecider
from freefall.safety.gate import SafetyGate
from freefall.server import dispatch
from freefall.server.dispatch import SessionBrain

TASK = "open gemini.google.com in Chrome"


def check(focus, *, after=0.1, mode="drive", line="press return"):
    """(verdict, seconds waited) when the client reports `focus` after `after` seconds."""

    async def main():
        t0 = time.monotonic()
        gate = SafetyGate(LocalDecider(), platform="windows", live=True)
        brain = NS(
            executor=NS(s=NS(mode=mode)),
            client_focus=lambda: focus if time.monotonic() - t0 >= after else None,
            interrupted=asyncio.Event(),
            killswitch=NS(stopped=False),
            task=TASK,
            confirmed=[],
            gate=gate,
        )
        cmd = parse_line(line)
        first = asyncio.ensure_future(gate.assess(cmd, None, TASK, targets=[]))
        assessment, _ = await SessionBrain._focus_report(brain, cmd, None, first, {"targets": []})
        waited = time.monotonic() - t0
        return (await assessment).action, waited

    return asyncio.run(main())


def test_return_in_the_address_bar_no_longer_asks():
    assert check({"role": "AXTextField", "title": "Address and search bar"})[0] == "allow"


def test_return_that_may_send_or_delete_still_asks():
    assert check({"role": "AXTextArea", "title": "Message"})[0] == "confirm"
    assert check({"role": "AXButton", "title": "Delete report"})[0] == "confirm"


def test_no_report_still_asks(monkeypatch):
    monkeypatch.setattr(dispatch, "FOCUS_REPORT_WAIT_S", 0.2)
    assert check(None)[0] == "confirm"


def test_only_return_and_space_in_drive_wait():
    assert check(None, mode="background")[1] < 0.05
    assert check(None, line='press ctrl+t')[1] < 0.05
