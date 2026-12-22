"""Exercise real SQLite writer contention and recovery on a disposable Maxless save."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import sqlite3
from threading import Event
import time


HEIGHT = 2**64
Y = Decimal(str(HEIGHT) + ".125")


def writer(path, delay, ready, release, times, clock):
    assert path.is_file() and path == path.resolve()
    with closing(sqlite3.connect(path.as_uri() + "?mode=rw", uri=True, timeout=20)) as db:
        db.execute("BEGIN IMMEDIATE")
        times["held"] = clock()
        ready.set()
        try:
            release.wait(delay)
        finally:
            times["releasing"] = clock()
            db.rollback()
            times["unlocked"] = clock()


def progress(times, responses):
    """Sample age while the controller awaits a reply and the test owns the lock.

    Include the parts before the first and after the last useful response. Count
    a new tick only when the observer actually received the status.
    """
    start = times["sent"]
    end = min(times["releasing"], times["answered"])
    changes = []
    for sec, tick in responses:
        if start <= sec < end and (not changes or tick > changes[-1][1]):
            changes.append((sec, tick))
    points = [start, *(sec for sec, _ in changes), end]
    longest = max(b - a for a, b in zip(points, points[1:]))
    ticks = changes[-1][1] - changes[0][1] if changes else 0
    return dict(observed_seconds=round(end - start, 6), progress_ticks=ticks,
                advancing_samples=max(0, len(changes) - 1), max_gap_seconds=round(longest, 6))


def responsive(summary):
    return (summary["observed_seconds"] >= 2.0 and summary["progress_ticks"] > 0
            and summary["max_gap_seconds"] <= 1.0)


def probe(call, watch, path, command, hold, record, expect_error=False):
    start = time.perf_counter()

    def now():
        return round(time.perf_counter() - start, 6)

    ready, release = Event(), Event()
    times = {}
    responses = []

    def save():
        times["sent"] = now()
        try:
            return call(command, timeout=120)
        except RuntimeError as error:
            return {"error": str(error)}
        finally:
            times["answered"] = now()

    with ThreadPoolExecutor(max_workers=2) as pool:
        lock = pool.submit(writer, path, hold, ready, release, times, now)
        try:
            if not ready.wait(30):
                lock.result()
                raise TimeoutError("No writer")
            pending = pool.submit(save)
            while not pending.done() and not lock.done():
                state = watch("status", timeout=60)
                responses.append([now(), state["ticks"]])
                if not pending.done():
                    time.sleep(0.085)
            answer = pending.result()
        finally:
            release.set()
            lock.result()

    summary = progress(times, responses)
    record(command, timing=times, answer=answer, responses=responses, **summary)
    if expect_error:
        assert "error" in answer and "busy" in answer["error"].lower(), answer
        assert times["answered"] < times["releasing"] and summary["observed_seconds"] >= 10, times
    else:
        assert answer == {"ok": True} and times["answered"] >= times["releasing"], (answer, times)
        assert times["releasing"] - times["held"] >= hold - 0.01, times
    return responsive(summary)


def check_lock(game, observer, launch, settle, interrupt, record):
    """Test short-lived contention, a declined save and a successful retry."""
    # Span two five-second busy handlers and the old ten-second control deadline.
    delay = 11.2
    path = game / "saves" / "Test" / "maxless" / "terrain.sqlite3"

    def marker(call, expected):
        player = settle(call, timeout=120, at_y=Y)["player"]
        local = HEIGHT - int(player["origin_y"])
        limit = time.monotonic() + 40
        while True:
            got = call("block", 1, local, 0)["block"]
            if got == "minecraft:" + expected:
                return got
            if time.monotonic() >= limit:
                raise AssertionError((expected, got))
            call("wait", 2)

    def reopen(call, expected):
        block = marker(call, expected)
        record("persisted-" + expected, y=str(Y), block=block)

    with launch("start", "--maxless") as (call, process, _):
        call("command", "gamemode spectator")
        call("wait", 10)
        call("command", f"tp @s 0.5 {Y} 0.5")
        settle(call, timeout=120, at_y=Y)
        call("command", "setblock ~1 ~ ~ emerald_block")
        marker(call, "emerald_block")
        with observer("start") as watch:
            watch("status")
            moved = probe(call, watch, path, "save", delay, record)
        # The acknowledgment alone must cover the marker, even before quit.
        interrupt(process)

    with launch("recover") as (call, process, _):
        reopen(call, "emerald_block")
        call("command", "setblock ~1 ~ ~ diamond_block")
        marker(call, "diamond_block")
        with observer("recover") as watch:
            watch("status")
            error_progress = probe(call, watch, path, "save-all", 35, record, expect_error=True)
        answer = call("save", timeout=120)
        assert answer == {"ok": True}, answer
        record("retry", answer=answer)
        interrupt(process)

    with launch("after-retry") as (call, _, _):
        reopen(call, "diamond_block")
    assert moved and error_progress, (moved, error_progress)


def check_parked(game, observer, launch, settle, interrupt, record):
    """Join in the Nether before the client has an Overworld origin."""
    db = game / "saves" / "Test" / "maxless" / "terrain.sqlite3"
    nether = "minecraft:the_nether"

    def arrived(call, dim, marker=None):
        until = time.monotonic() + 120
        while time.monotonic() < until:
            state = call("status")
            pos = (state.get("player") or {}).get("position", [])
            if (state.get("dimension") == dim and state.get("chunks")
                    and not state.get("terrain_loading") and not state.get("pending_chunks")
                    and pos and abs(pos[1] - 91) < 0.01):
                if not marker or call("block", 1, 91, 0)["block"] == "minecraft:" + marker:
                    record("arrived", dimension=dim, marker=marker, position=pos)
                    return
            call("wait", 4)
        raise AssertionError((dim, marker, state.get("dimension")))

    with launch("depart", "--maxless") as (call, _, _):
        call("command", "gamemode spectator")
        call("wait", 8)
        call("command", "tp @s 0.5 91 0.5")
        arrived(call, "minecraft:overworld")
        call("command", "setblock 1 91 0 emerald_block")
        arrived(call, "minecraft:overworld", "emerald_block")
        call("command", "execute in minecraft:the_nether run tp @s 0.5 91 0.5")
        arrived(call, nether)

    with launch("nether", other_dimension=nether) as (call, process, _):
        arrived(call, nether)
        call("command", "setblock 1 91 0 diamond_block")
        arrived(call, nether, "diamond_block")
        with observer("nether") as watch:
            watch("status")
            moved = probe(call, watch, db, "save-all", 11.2, record)
        interrupt(process)

    with launch("confirm", other_dimension=nether) as (call, _, _):
        arrived(call, nether, "diamond_block")
        call("command", "execute in minecraft:overworld run tp @s 0.5 91 0.5")
        arrived(call, "minecraft:overworld", "emerald_block")
        record("both-dimensions-recovered")
    assert moved, "No continuous status replies during the Nether save"
