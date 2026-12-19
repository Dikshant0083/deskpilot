"""Live mode with the Deskpilot app as the client: what the model is told, and what it is not."""

import asyncio
import json
from io import BytesIO
from unittest.mock import AsyncMock

import pytest
from PIL import Image, ImageDraw

from freefall.config import Config
from freefall.live.agent import LIVE_PROMPT
from freefall.live.base import LiveEvent
from freefall.live.sketch import find_canvas, strokes
from freefall.server.session import SKETCH_BATCH, Session
from freefall.types import Frame


def live(run, capabilities=("open",), mode="dry-run"):
    async def main():
        s = Session(Config(provider="fake:scripted", decider="local", grounder="", live_provider="fake:fixture"))
        s.capabilities, s.platform, s.mode, s.emit = set(capabilities), "windows", mode, AsyncMock()
        await s.live_start()
        try:
            return await run(s)
        finally:
            await s.live_stop()

    return asyncio.run(main())


@pytest.mark.parametrize("mode, preview", [("dry-run", True), ("drive", False)])
def test_the_app_prompt_names_its_own_commands(mode, preview):
    async def system(s):
        return s.live.backend.system

    prompt = live(system, mode=mode)
    assert prompt.startswith(LIVE_PROMPT[:200])
    assert 'open "Notepad"' in prompt and 'open "Chrome profile ' in prompt and "{" not in prompt
    assert ("This is Preview" in prompt) is preview
    assert 'open "Chrome https://example.com"' in prompt
    assert "sketch" in prompt and "- draw(lines)" not in prompt and "- task(op, text)" in prompt
    assert live(system, capabilities=()) == LIVE_PROMPT


def test_only_tools_the_app_can_show_are_offered():
    async def tools(s):
        return set(s.live.backend.tools)

    assert live(tools) == {"act", "find", "check", "say", "task", "sketch"}
    assert live(tools, capabilities=("open", "draw")) == {"act", "find", "check", "say", "task", "sketch", "draw"}
    assert "sketch" not in live(tools, capabilities=())


def test_the_offline_checker_never_says_yes():
    async def check(s):
        return await s.live.tool_check("Is the mail sent?")

    r = live(check)
    assert r["ok"] is False and "answer" not in r


def test_an_answered_request_is_not_repeated_in_the_next_transcript():
    async def talk(s):
        for ev in (
            LiveEvent("transcript_in", text="open notes"),
            LiveEvent("transcript_out", text="Done."),
            LiveEvent("turn_complete"),
            LiveEvent("transcript_in", text="close it"),
        ):
            await s.live._on_event(ev)
        return [c.kwargs["text"] for c in s.emit.await_args_list if c.kwargs.get("role") == "user"]

    assert live(talk) == ["open notes", "close it"]


CANVAS = (100, 200, 900, 700)


def screen(strokes=(), canvas=CANVAS):
    """A dark 1000 x 800 screen with a white canvas and `strokes` on it."""
    img = Image.new("L", (1000, 800), 40)
    ImageDraw.Draw(img).rectangle(canvas, fill=255)
    for s in strokes:
        ImageDraw.Draw(img).line(s, fill=0, width=3)
    buf = BytesIO()
    img.save(buf, "JPEG")
    return buf.getvalue()


def lines_to_strokes(lines):
    out = []
    for i, line in enumerate(lines):
        if line == "hold mouse":
            out.append([tuple(map(int, lines[i - 1].split()[1:]))])
        elif line.startswith("move") and out and lines[i + 1] != "hold mouse":
            out[-1].append(tuple(map(int, line.split()[1:])))
    return out


def sketch(shapes, area=(), elements=(), fail_at=None, mode="dry-run", jpeg=None):
    """(tool result, batches of lines sent) for a 1000 x 800 screen."""

    async def run(s):
        s.ring.push(Frame(jpeg or screen(), 1000, 800, s.clock.now()))
        s.elements.receive(
            {"table": "t1", "frame_seq": 1, "frame": [1000, 800], "elements": [dict(e, n=i) for i, e in enumerate(elements, 1)]}
        )
        sent = []

        async def emit(kind, **data):
            if kind == "computer.commands":
                sent.append([c["line"] for c in data["cmds"]])
                ok = len(sent) != fail_at
                for c in data["cmds"]:
                    r = {"cmd_id": c["cmd_id"], "ok": ok, "error": None if ok else "interrupted"}
                    await s.receive(json.dumps({"type": "computer.command.results", "data": {"results": [r]}}))

        s.emit = emit
        s.consent, s.modes, s.scripted_ok = True, {"dry-run", "drive"}, lambda mode: True
        return await s.live.tool_sketch(shapes, area), sent

    return live(run, mode=mode)


DIAGRAM = ['box 50 100 300 300 "Sea"', "arrow 300 200 600 200", 'circle 750 200 100 "Cloud"']


@pytest.mark.parametrize("mode", ["dry-run", "drive"])
def test_a_diagram_is_drawn_in_whole_strokes_inside_the_canvas(mode):
    result, sent = sketch(DIAGRAM, area=[0, 0, 500, 500], mode=mode)
    assert result == {"ok": True, "drawn": 3, "already_there": 0}, "the canvas counts, not the model's guess"
    lines = [line for batch in sent for line in batch]
    assert len(sent) < len(lines) / 20
    for batch in sent:
        assert batch[-1] == "release mouse" and batch.count("hold mouse") == batch.count("release mouse")
        assert len(batch) < SKETCH_BATCH + 60
    points = [tuple(map(int, line.split()[1:])) for line in lines if line.startswith("move")]
    left, top, right, bottom = CANVAS
    assert all(left < x < right and top < y < bottom for x, y in points)


def test_the_same_drawing_again_adds_only_what_is_missing():
    whole = lines_to_strokes([line for batch in sketch(DIAGRAM)[1] for line in batch])
    result, sent = sketch(DIAGRAM, jpeg=screen(whole))
    assert result["ok"] and not sent, result
    cut = whole[: len(whole) // 2]
    result, sent = sketch(DIAGRAM, jpeg=screen(cut))
    rest = lines_to_strokes([line for batch in sent for line in batch])
    assert result["ok"] and rest == whole[len(cut) :]
    moved = ['box 55 110 305 310 "Sea"']
    result, sent = sketch(moved, jpeg=screen(whole))
    assert not sent and "already drawn" in result["error"], "beside the first one it would be a mess"
    result, sent = sketch(['box 50 500 300 700 "Rain"'], jpeg=screen(whole))
    assert result["ok"] and sent


def test_paint_is_given_its_brush_first():
    tools = [dict(role="AXRadioButton", title=t, x=50 + 60 * i, y=100, w=50, h=60) for i, t in enumerate(("Brushes", "Pencil", "Eraser"))]
    assert sketch(DIAGRAM, elements=tools)[1][0][0] == "click 75 115"
    assert sketch(DIAGRAM, elements=tools[:1])[1][0][0].startswith("move")


def test_strokes_never_touch_a_button_and_stop_when_the_user_does():
    button = dict(role="AXButton", title="Send", x=150, y=300, w=60, h=30)
    result, sent = sketch(["line 0 800 1000 800"], elements=[button])
    assert result["ok"] and sent, "clear of the button"
    over = ["path 90 220 110 225"]
    result, sent = sketch(over, elements=[button])
    assert not sent and "'Send'" in result["error"]
    result, sent = sketch(over, area=[300, 400, 800, 800], elements=[button])
    assert result["ok"] and sent
    result, sent = sketch(DIAGRAM, fail_at=2)
    assert len(sent) == 2 and not result["ok"] and result["error"].startswith("interrupted. Part of it")


def test_a_dark_canvas_needs_an_area():
    dark = screen(canvas=(0, 0, 60, 60))
    assert find_canvas(dark) is None
    result, sent = sketch(DIAGRAM, jpeg=dark)
    assert not sent and "found no canvas" in result["error"]


@pytest.mark.parametrize(
    "shape",
    ["", "blob 1 2", "box 1 2 3", "box 0 0 2000 10", 'circle 10 10 100', "text 500 500", 'text 500 500 "नमस्ते"',
     'box 0 0 20 20 "far too long for this"', 'arrow 0 0 9 9 "x"', "line 5 5 5 5", None],
)  # fmt: skip
def test_shapes_that_cannot_be_drawn_say_why(shape):
    with pytest.raises(ValueError):
        strokes([shape], (0, 0, 800, 600))


def test_labels_stay_inside_their_shape():
    for s in strokes(['box 100 100 300 200 "Evaporation from the sea"', 'oval 500 500 900 900 "CO\u2082 caf\u00e9"'], (0, 0, 999, 799)):
        xs, ys = zip(*s)
        assert (100 <= min(xs) and max(xs) <= 300 and 80 <= min(ys) and max(ys) <= 160) or min(xs) >= 499
