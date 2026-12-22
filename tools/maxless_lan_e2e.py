#!/usr/bin/env python3
"""Exercise two native Maxless players on one machine, using prebuilt Horizon binaries.

Example:
  python tools/maxless_lan_e2e.py --bins target/fast --resources RESOURCES --out NEW_DIR

The host is a real offscreen client with its integrated server. HORIZON_TEST_LOOPBACK
binds the test listener to localhost and disables multicast. No external server,
profile, LAN discovery, or server configuration file is needed. The same save is
reopened without --maxless. In the full run, failed separation still permits a
nearby restart check, but the process exits nonzero.
"""

import argparse
import itertools
import json
import math
import os
import re
import subprocess
import sys
import tempfile
import time
from contextlib import ExitStack, contextmanager
from decimal import Decimal, getcontext
from pathlib import Path

import lab

NAMES = ("MaxlessHost", "MaxlessPeer")
TOWER = (*NAMES, "MaxlessNorth", "MaxlessSouth")
STACK = (*TOWER, "MaxlessWest")
NEAR = ("210.25", "210.25")
FAR = ("18446744073709551616.125", "-18446744073709551616.125")
HEIGHT = 2**64
SKY_BASE = 1 << 300
MARKER = (1, 0)  # identical X/Z in all frames
EPS = Decimal("0.001")


class Failure(Exception):
    """One failed game or control observation."""


def check(ok, message):
    if not ok:
        raise Failure(message)


def wait_for(label, read, accepted, seconds):
    until = time.monotonic() + seconds
    interval = 0.25
    while True:
        value = read()
        if accepted(value):
            return value
        remaining = until - time.monotonic()
        if remaining <= 0:
            raise Failure(f"{label} timed out after {seconds}s, last observation {value}")
        time.sleep(min(interval, remaining))
        interval = min(interval * 1.2, 1.0)


class Report:
    def __init__(self, args):
        self.args = args
        self.start = time.monotonic()
        self.path = args.out / "report.json"
        self.data = {
            "scenario": args.scenario,
            "seed": args.seed,
            "render_distance": args.distance,
            "transport": "127.0.0.1",
            "players": STACK
            if args.scenario == "gravity"
            else TOWER[:3]
            if args.scenario == "spectators"
            else TOWER
            if args.scenario == "tower"
            else NAMES[:1]
            if args.scenario == "visibility"
            else NAMES,
            "result": "running",
            "stages": {},
            "observations": [],
        }

    def record(self, name, **values):
        entry = dict(name=name, seconds=round(time.monotonic() - self.start, 3), **values)
        self.data["observations"].append(entry)
        tmp = self.path.with_suffix(".tmp")
        tmp.write_text(json.dumps(self.data, indent=2) + "\n", encoding="utf-8")
        tmp.replace(self.path)
        print(name, json.dumps(values)[:440], flush=True)

    def stage(self, name, pair, action):
        try:
            action()
        except Failure as err:
            self.data["stages"][name] = "failed"
            self.record(
                name,
                result="failed",
                error=str(err),
                diagnostics=[game.diagnostics() for game in pair],
            )
            return False
        self.data["stages"][name] = "passed"
        self.record(name, result="passed")
        return True

    def blocked(self, name, reason):
        self.data["stages"][name] = "blocked"
        self.record(name, result="blocked", reason=reason)


def game_env(home):
    # No inherited launcher session, mods, default control socket or external profile.
    env = {
        k: v
        for k, v in os.environ.items()
        if not k.upper().startswith("HORIZON_")
        and k.upper() not in {"ALL_PROXY", "HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY"}
    }
    for name in (
        "HORIZON_HOME",
        "HORIZON_LAUNCHER_HOME",
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "HORIZON_LAUNCHER_TRASH",
        "HORIZON_LAUNCHER_CLIPBOARD",
        "HORIZON_LAUNCHER_DESKTOP",
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
    ):
        folder = home / name
        folder.mkdir(parents=True)
        env[name] = str(folder)
    return lab.game_env(
        env,
        HORIZON_TEST_LOOPBACK="1",
        # The game requests profile keys even for offline worlds. Keep discovery
        # local as in test_management_protocol_parity.py.
        HORIZON_API_DISCOVERY="http://127.0.0.1:9/",
        NO_PROXY="127.0.0.1,localhost",
        RUST_MIN_STACK="16777216",
    )


def check_power_snapshot(row, player):
    """Check the full origin and both compact positions without decimal expansion."""
    import hashlib

    power = 8388606
    raw = player.get("origin_hex")
    check(isinstance(raw, str) and len(raw) <= (1 << 21) + 1, "Missing bounded hex origin")
    origin = int(raw, 16)
    side = 1 if origin > 0 else -1
    offset = origin - (side << power)
    check(abs(offset) < 65536 and origin % 16 == 0, "Unexpected power frame")
    row["power"] = ("#2^" if side > 0 else "#-2^") + str(power)
    row["origin_offset"] = offset
    local = Decimal(str(row["position"][1]))
    row["offset"] = str(Decimal(offset) + local)
    check(row["window_min_y"] == -192 and row["window_height"] == 640, "Incorrect window")

    for name, delta in [("origin_y", Decimal(0)), ("global_y", local)]:
        block = math.floor(delta)
        signed = (origin + block).to_bytes(1 << 20, "big", signed=True)
        digest = hashlib.sha256(signed[:-2]).hexdigest()
        low = int.from_bytes(signed[-2:], "big")
        interval, sep, rest = row[name].partition(":")
        check(interval == "#" + digest and sep, f"Incorrect {name} prefix")
        check(abs(Decimal(rest) - low - (delta - block)) <= EPS, f"Incorrect {name} offset")


class Client:
    def __init__(self, report, index, run, endpoint):
        self.report, self.args = report, report.args
        self.name, self.x = STACK[index], 0.5 + 3 * index
        self.label = f"{run}-{self.name}"
        self.game = self.args.out / self.name / "game"
        self.game.mkdir(parents=True, exist_ok=True)
        if run == "first":
            (self.game / "options.txt").write_text(
                "version:5023\nmaxFps:30\ntutorialStep:none\n"
                + (
                    'renderClouds:"false"\nsimulationDistance:5\n'
                    if self.args.scenario in ("visibility", "vertical-visibility", "skybox")
                    else ""
                ),
                encoding="utf8",
            )
        self.env = game_env(self.args.out / self.name / run)
        self.endpoint = endpoint
        self.last = None

    def call(self, *words, timeout=30):
        what = f"{self.label} {words[0]}"
        check(self.process.poll() is None, f"{what}: process exited {self.process.returncode}")
        try:
            result = subprocess.run(
                [self.args.ctl, "--socket", self.endpoint, *map(str, words)],
                cwd=self.game,
                env=self.env,
                capture_output=True,
                check=False,
                timeout=timeout,
                stdin=subprocess.DEVNULL,
            )
        except subprocess.TimeoutExpired:
            raise Failure(f"{what}: no control reply in {timeout}s") from None
        # Never include the endpoint contents, environment or unfiltered control
        # replies in reports. status in particular contains a clipboard field.
        try:
            answer = json.loads(result.stdout.decode("utf-8").strip().splitlines()[-1])
        except (IndexError, ValueError):
            raise Failure(f"{what}: invalid control reply, exit {result.returncode}") from None
        check(
            isinstance(answer, dict) and result.returncode == 0 and "error" not in answer,
            f"{what}: control rejected request, exit {result.returncode}",
        )
        return answer

    def read_position(self):
        status = self.call("status")
        player = status.get("player") or {}
        self.last = {
            k: status.get(k)
            for k in ("dimension", "screen", "chunks", "pending_chunks", "terrain_loading", "ticks")
        }
        self.last.update(
            {
                k: player.get(k)
                for k in ("position", "origin_y", "global_y", "window_min_y", "window_height")
            }
        )
        self.last["loaded"] = (status.get("server") or {}).get("loaded")
        if self.args.scenario == "power-anchors" and player.get("origin_hex"):
            check_power_snapshot(self.last, player)
        return self.last

    def snapshot(self):
        self.read_position()
        if self.args.scenario == "portals" and self.last["dimension"] in (
            "minecraft:the_nether",
            "minecraft:the_end",
        ):
            return self.last
        if "power" in self.last:
            return self.last
        origin, y = self.last["origin_y"], self.last["global_y"]
        check(
            isinstance(origin, str)
            and re.fullmatch(r"-?[0-9]+", origin)
            and isinstance(y, str)
            and re.fullmatch(r"-?[0-9]+(?:\.[0-9]+)?", y),
            f"{self.label}: Maxless coordinates missing or malformed",
        )
        check(int(Decimal(origin)) % 16 == 0, f"{self.label}: unaligned origin")
        check(
            isinstance(self.last["position"], list)
            and len(self.last["position"]) == 3
            and all(isinstance(n, (int, float)) for n in self.last["position"]),
            f"{self.label}: no numeric local position",
        )
        if self.last["window_height"] is not None:
            actual = self.last["window_height"]
            expected = getattr(self.args, "window_height", 640)
            check(
                actual == expected and self.last["window_min_y"] == 128 - expected // 2,
                f"{self.label}: unexpected active height {actual}",
            )
        local = Decimal(str(self.last["position"][1]))
        check(
            abs(Decimal(y) - Decimal(origin) - local) <= Decimal("0.00001"),
            f"{self.label}: global and local Y disagree",
        )
        return self.last

    def diagnostics(self):
        info = {"client": self.label, "last": self.last, "exit": self.process.poll()}
        if self.process.poll() is None:
            try:
                lines = self.call("chat-log", 5, timeout=5).get("chat", [])
                info["chat"] = [
                    s[:300]
                    for s in lines
                    if isinstance(s, str)
                    and not re.search(r"token|auth|password|[a-f0-9]{32}", s, re.IGNORECASE)
                ]
            except (Failure, OSError):
                pass
        return info

    def command(self, command):
        self.report.record("command", client=self.name, text=command)
        self.call("command", command)

    def teleport(self, y):
        self.command(f"tp @s {self.x} {y} 0.5")

    def move(self, key):
        self.call("key", key, "down")
        try:
            self.call("wait", 14)
        finally:
            self.call("key", key, "up")
        self.call("wait", 15)

    def write(self, y, block):
        self.command(f"setblock {MARKER[0]} {y} {MARKER[1]} minecraft:{block}")

    def probe(self, y):
        # The control block probe reads the resident frame, the command above
        # takes an absolute Y. Verify the origin did not change between calls.
        before = self.snapshot()["origin_y"]
        local = y - int(before)
        width = self.last["window_height"] or 384
        check(
            128 - width // 2 <= local < 128 + width // 2,
            f"{self.label}: {y} outside frame at {before}",
        )
        result = self.call("block", MARKER[0], local, MARKER[1])
        after = self.snapshot()["origin_y"]
        return {
            "client": self.name,
            "absolute_y": str(y),
            "origin_y": before,
            "local_pos": result.get("pos"),
            "block": result.get("block"),
            "loaded": result.get("loaded"),
            "stable": before == after,
        }

    def capture(self, name):
        if self.args.no_screenshots:
            return
        image = self.args.out / f"{self.label}-{name}.png"
        self.call("key", "f3", "tap")
        try:
            self.call("wait", 4)
            self.call("screenshot", image, timeout=60)
            check(image.is_file() and image.stat().st_size > 0, f"Missing capture {image.name}")
            self.report.record("capture", client=self.name, file=image.name)
        finally:
            self.call("key", "f3", "tap")

    def close(self):
        process = self.process
        clean = False
        try:
            if process.poll() is None and self.endpoint.exists():
                self.call("quit", timeout=60)
                process.wait(timeout=90)
                clean = process.returncode == 0
        except (Failure, OSError, subprocess.TimeoutExpired):
            pass
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=15)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=15)
        self.report.record("shutdown", client=self.label, clean=clean, exit=process.returncode)
        check(clean, f"{self.label}: unclean shutdown, exit {process.returncode}")


@contextmanager
def launch(report, run, port=None, peer_index=1):
    args = report.args
    # TCP control capability files live outside the artifacts and are erased
    # even when Horizon crashes before it can remove its own endpoint.
    with tempfile.TemporaryDirectory(prefix="maxless-ctl-") as private:
        game = Client(
            report, peer_index if port is not None else 0, run, Path(private) / "control.json"
        )
        cmd = [
            args.client,
            "--game-dir",
            game.game,
            "--resources",
            args.resources,
            "--headless"
            if args.scenario == "tower"
            or (args.scenario == "vertical-visibility" and port is not None)
            or (
                (
                    args.scenario in ("lighting", "sleep", "spectators")
                    or (args.scenario == "dedicated" and not args.far_terrain)
                    or args.scenario.startswith("portal-")
                )
                and args.no_screenshots
            )
            or (args.scenario == "gravity" and (port is not None or args.no_screenshots))
            else "--offscreen",
            "--no-pause",
            "--width",
            "960",
            "--height",
            "540",
            "--name",
            game.name,
            "--control-socket",
            game.endpoint,
            "--render-distance",
            str(args.distance),
        ]
        if port is None:
            cmd += ["--world", "MaxlessLAN", "--seed", str(args.seed), "--creative"]
            if run == "first":
                cmd += ["--maxless"]
                if args.scenario == "skybox":
                    cmd += ["--maxless-ceiling", str(SKY_BASE + 1664)]
                if args.scenario in (
                    "skybox",
                    "lighting",
                    "sleep",
                    "spectators",
                    "visibility",
                    "vertical-visibility",
                    "far-terrain",
                ) or args.scenario.startswith("portal-"):
                    cmd += ["--maxless-spacing", "4096"]
        else:
            cmd += ["--server", f"127.0.0.1:{port}"]
        log = args.out / (game.label + ".log")
        with log.open("wb") as output:
            game.process = subprocess.Popen(
                cmd,
                cwd=game.game,
                env=game.env,
                stdin=subprocess.DEVNULL,
                stdout=output,
                stderr=subprocess.STDOUT,
            )
        started = False
        try:
            report.record("launch", client=game.label, pid=game.process.pid, log=log.name)

            def ready():
                check(game.process.poll() is None, f"{game.label}: startup failed, see {log.name}")
                return game.endpoint.exists()

            wait_for(game.label + " control", ready, bool, args.startup_timeout)
            game.call(
                "wait-for",
                "loaded",
                "--timeout",
                args.startup_timeout,
                timeout=args.startup_timeout + 10,
            )
            hello = game.call("hello")
            report.record(
                "loaded",
                client=game.label,
                state=game.snapshot(),
                protocol=hello.get("protocol"),
                release=hello.get("release"),
            )
            started = True
            yield game
        except Failure:
            if not started:
                report.record("startup-failure", log=log.name, diagnostics=game.diagnostics())
            raise
        finally:
            # Preserve the primary diagnostic when teardown also fails.
            failing = sys.exc_info()[0] is not None
            try:
                game.close()
            except Failure:
                if not failing:
                    raise


@contextmanager
def connected(report, run):
    with launch(report, run) as host:
        port = host.call("lan", "open", 0, "commands")["port"]
        check(isinstance(port, int) and 0 < port < 65536, "Invalid loopback port")
        with ExitStack() as stack:
            players = len(report.data["players"])
            peers = [
                stack.enter_context(launch(report, run, port, index)) for index in range(1, players)
            ]
            names = {peer.name for peer in peers}

            def roster():
                lan = host.call("lan", "status")
                check(
                    lan.get("open") and lan.get("guest_commands") and lan.get("port") == port,
                    "Integrated server did not retain its test listener and guest commands",
                )
                return [
                    {k: g.get(k) for k in ("name", "placed", "loaded", "game_mode", "chunks")}
                    for g in lan.get("guests", [])
                ]

            guests = wait_for(
                "guest login",
                roster,
                lambda rows: names.issubset(
                    {g["name"] for g in rows if g["placed"] and g["loaded"]}
                ),
                report.args.timeout,
            )
            report.record("roster", run=run, port=port, guests=guests)
            yield (host, *peers)
        # Stop the external client first. Keep the host alive for its final
        # player-data write before taking the integrated server down.
        wait_for(
            "guest logout",
            roster,
            lambda rows: all(g["name"] not in names for g in rows),
            report.args.timeout,
        )
        host.call("save", timeout=120)


def ready(position):
    return (
        position["dimension"] == "minecraft:overworld"
        and position["loaded"] is not False
        and position["chunks"]
        and not position["pending_chunks"]
        and not position["terrain_loading"]
    )


def positions(pair, label, targets):
    """Both clients must be at their destinations in the same observation."""

    def arrived(rows):
        for player, row, y in zip(pair, rows, targets):
            x, _, z = row["position"]
            if (
                not ready(row)
                or abs(x - player.x) > 0.001
                or abs(z - 0.5) > 0.001
                or abs(Decimal(row["global_y"]) - Decimal(y)) > EPS
            ):
                return False
        return True

    report = pair[0].report
    rows = wait_for(label, lambda: [g.snapshot() for g in pair], arrived, report.args.timeout)
    report.record(label, expected=targets, states=rows)
    return rows


def travel(pair, targets, label):
    for game, target in zip(pair, targets):
        game.teleport(target)
        game.call("wait", 4)  # each teleport gets its own server turn
    return positions(pair, label, targets)


def markers(pair, expected):
    def correct(rows):
        for row, (y, block) in zip(rows, expected):
            local = y - int(row["origin_y"])
            if (
                not row["stable"]
                or not row["loaded"]
                or row["block"] != "minecraft:" + block
                or row["local_pos"] != [MARKER[0], local, MARKER[1]]
            ):
                return False
        return True

    def read():
        return [g.probe(y) for g, (y, _) in zip(pair, expected)]

    report = pair[0].report
    rows = wait_for("marker replication", read, correct, report.args.timeout)
    report.record("markers", reads=rows)


def tracking(pair, together):
    """Check actual tracked entities, not the global tab list or line of sight."""
    states = [game.snapshot() for game in pair]

    def read():
        return [
            [e["pos"] for e in game.call("entities", 512, "minecraft:player")["entities"]]
            for game in pair
        ]

    def visible(rows):
        if not together:
            return not any(rows)
        for i, tracked in enumerate(rows):
            if len(tracked) != 1:
                return False
            x, local_y, z = tracked[0]
            other = states[1 - i]
            if "power" in states[i]:
                if states[i]["power"] != other.get("power"):
                    return False
                gap = (
                    Decimal(states[i]["origin_offset"])
                    + Decimal(str(local_y))
                    - Decimal(other["offset"])
                )
            else:
                gap = (
                    Decimal(states[i]["origin_y"])
                    + Decimal(str(local_y))
                    - Decimal(other["global_y"])
                )
            if abs(x - pair[1 - i].x) > 0.1 or abs(z - 0.5) > 0.1 or abs(gap) > Decimal("0.1"):
                return False
        return True

    report = pair[0].report
    rows = wait_for("peer tracking", read, visible, report.args.timeout)
    report.record("tracking", together=together, local_positions=rows)


def prepare(pair):
    for game in pair:
        game.command("gamemode spectator")
        wait_for(
            game.name + " spectator",
            lambda game=game: game.call("state").get("gamemode"),
            lambda mode: mode == "spectator",
            game.args.timeout,
        )
    travel(pair, NEAR, "adjacent")
    pair[0].write(210, "diamond_block")
    markers(pair, [(210, "diamond_block")] * 2)


def overlap(pair):
    host, peer = pair
    tracking(pair, True)
    # Both fit in the overlap. Each player leads one crossing while the other
    # holds position, so dragging either passenger along is a failure.
    for actor, other, key, y, step, block in (
        (host, peer, "space", "222.5", 128, "diamond_block"),
        (peer, host, "shift", "161.5", -128, "gold_block"),
    ):
        if step < 0 and actor.snapshot()["origin_y"] == "0":
            # Independent per-player origins can keep the stationary peer in
            # frame zero. Put that player above the seam before testing descent.
            actor.teleport("225.5")
            positions(pair, "peer-above-seam", (NEAR[0], "225.5"))
        actor.teleport(y)
        before = positions(pair, "before-" + key, tuple(y if p is actor else NEAR[0] for p in pair))
        start = int(before[pair.index(actor)]["origin_y"])
        actor.move(key)

        def crossed(rows, start=start, step=step):
            moving, still = rows
            new_y = Decimal(moving["global_y"])
            return (
                all(map(ready, rows))
                and int(moving["origin_y"]) == start + step
                and (new_y > 224 if step > 0 else new_y < 160)
                and abs(Decimal(still["global_y"]) - Decimal(NEAR[0])) <= EPS
            )

        states = wait_for(
            "joint " + key,
            lambda actor=actor, other=other: [actor.snapshot(), other.snapshot()],
            crossed,
            actor.args.timeout,
        )
        actor.report.record(
            "rebase", leader=actor.name, key=key, leader_state=states[0], other_state=states[1]
        )
        markers(pair, [(210, block)] * 2)
        if step > 0:
            other.write(210, "gold_block")
            markers(pair, [(210, "gold_block")] * 2)
        actor.teleport(NEAR[0])
        positions(pair, "together-" + key, NEAR)
        tracking(pair, True)
    host.capture("nearby")


DISTANT_BLOCKS = [(HEIGHT, "emerald_block"), (-HEIGHT, "redstone_block")]


def separate(pair):
    for game, (y, block) in zip(pair, DISTANT_BLOCKS):
        game.write(y, block)
    # Do not accept two independently timed successes if the second edit
    # replaced the first. Read both after both writes and again after ticks.
    markers(pair, DISTANT_BLOCKS)
    pair[0].call("wait", 20)
    positions(pair, "independent-positions", FAR)
    markers(pair, DISTANT_BLOCKS)
    for game in pair:
        game.capture("split")


def reunite(pair):
    host, peer = pair
    peer.teleport(FAR[0])
    positions(pair, "reunited-at-high-marker", (FAR[0], FAR[0]))
    tracking(pair, True)
    markers(pair, [DISTANT_BLOCKS[0]] * 2)
    peer.write(HEIGHT, "lapis_block")
    markers(pair, [(HEIGHT, "lapis_block")] * 2)
    host.write(HEIGHT, "emerald_block")
    markers(pair, [DISTANT_BLOCKS[0]] * 2)


def restored(pair, targets, blocks):
    # No teleport, command, gamemode change or marker repair before these reads.
    positions(pair, "saved-locations", targets)
    markers(pair, blocks)
    tracking(pair, targets == NEAR)
    for game in pair:
        game.capture("reopened")


def command_travel(pair):
    """Begin separated after restart. Visit another player by name, then teleport both users in one turn."""
    host, peer = pair

    def same_destination(y):
        def both(rows):
            return all(
                ready(row)
                and abs(Decimal(row["global_y"]) - Decimal(y)) < EPS
                and abs(row["position"][0] - 0.5) < 0.001
                and abs(row["position"][2] - 0.5) < 0.001
                for row in rows
            )

        rows = wait_for(
            "same destination", lambda: [game.snapshot() for game in pair], both, host.args.timeout
        )
        host.report.record("shared-destination", states=rows)
        peer.command("tp @s ~3 ~ ~")
        positions(pair, "adjacent-after-teleport", (y, y))
        tracking(pair, True)

    peer.command(f"tp @s {host.name}")
    same_destination(FAR[0])
    markers(pair, [DISTANT_BLOCKS[0]] * 2)

    y = (1 << 207) + 232
    host.command(f"tp @a 0.5 {y}.125 0.5")
    same_destination(f"{y}.125")
    peer.write(y, "amethyst_block")
    markers(pair, [(y, "amethyst_block")] * 2)
    travel(pair, FAR, "commands-return")
    markers(pair, DISTANT_BLOCKS)
    tracking(pair, False)


def portal_travel(report):
    """The host pins Y 100. The peer's high return portal must be reopened from disk."""
    y = 2**65 + 117
    end_y = -(2**66) + 105

    def observe(game):
        row = game.read_position()
        check(row["screen"] not in ("title", "disconnected"), "Lost the connection during travel")
        return row

    def arrival(game, dimension, y=None):
        def landed(row):
            return (
                row["dimension"] == "minecraft:" + dimension
                and row["screen"] == "playing"
                and row["position"]
                and row["chunks"]
                and not row["terrain_loading"]
                and row["loaded"] is not False
                and not row["pending_chunks"]
                and (
                    y is None
                    or (row["global_y"] is not None and abs(Decimal(row["global_y"]) - y) <= EPS)
                )
            )

        state = wait_for(dimension, lambda: observe(game), landed, game.args.timeout)
        if dimension != "overworld":
            check(
                state["origin_y"] is None and state["global_y"] is None,
                "A non-Maxless dimension applied an Overworld height",
            )
        report.record("portal-arrival", player=game.name, state=state)
        return state

    def mode(game, value):
        game.command("gamemode " + value)
        wait_for(
            value,
            lambda: game.call("state").get("gamemode"),
            lambda v: v == value,
            game.args.timeout,
        )

    def site(game, height, kind):
        mode(game, "spectator")
        game.command(f"tp @s 0.5 {height} 4.5 180 0")
        arrival(game, "overworld", height)
        game.call("wait", 20)
        game.command("fill ~-3 ~ ~-6 ~3 ~4 ~1 air")
        game.command("fill ~-3 ~-1 ~-6 ~3 ~-1 ~1 smooth_stone")
        if kind == "nether":
            game.command("fill ~-1 ~-1 ~-4 ~2 ~3 ~-4 obsidian")
            game.command("fill ~ ~ ~-4 ~1 ~2 ~-4 minecraft:nether_portal[axis=x]")
            game.command("spawnpoint @s ~ ~ ~")
        else:
            game.command("fill ~-1 ~ ~-5 ~1 ~ ~-3 end_portal")
        markers((game,), [(height, kind + "_portal")])
        mode(game, "creative")
        game.call("wait", 6)
        game.command("tp @s ~ ~ ~-4")

    with connected(report, "first") as pair:
        host, peer = pair
        mode(host, "spectator")
        host.teleport("100")
        arrival(host, "overworld", 100)
        host.write(117, "diamond_block")
        markers((host,), [(117, "diamond_block")])
        site(peer, y, "nether")
        exit_pos = arrival(peer, "the_nether")["position"]
        peer.call("wait", 24)
        peer.capture("nether")
        mode(peer, "spectator")
        peer.command("tp @s ~ ~ ~3")
        peer.call("wait", 32)
        arrival(peer, "the_nether")
        markers((host,), [(117, "diamond_block")])
        report.data["stages"]["enter-nether"] = "passed"

    with connected(report, "restart") as pair:
        host, peer = pair
        arrival(host, "overworld", 100)
        arrival(peer, "the_nether")
        peer.call("wait", 24)
        x, local_y, z = exit_pos
        peer.command(f"tp @s {x} {local_y} {z}")
        peer.call("wait", 6)
        mode(peer, "creative")
        arrival(peer, "overworld", y)
        markers(pair, [(117, "diamond_block"), (y, "nether_portal")])
        peer.capture("returned")
        report.data["stages"]["return-from-nether"] = "passed"
        # Retire the high window again. The End exit must find the personal
        # point at Y 2^65 + 117, including through the first credits screen.
        site(peer, end_y, "end")
        arrival(peer, "the_end")
        peer.call("wait", 55)
        peer.command("setblock 101 49 0 end_portal")
        peer.call("wait", 10)
        peer.command("tp @s 101.5 49 0.5")
        wait_for(
            "credits", lambda: observe(peer)["screen"], lambda s: s == "win", peer.args.timeout
        )
        peer.call("key", "escape", "tap")
        last = arrival(peer, "overworld", y)
        check(abs(last["position"][2] - 4.5) < 0.05, "End exit lost the personal spawn")
        markers(pair, [(117, "diamond_block"), (y, "nether_portal")])
        peer.call("look", 174, 12)
        peer.call("wait", 12)
        peer.capture("after-credits")
        report.data["stages"]["end-credits"] = "passed"


def spectators(report):
    """Follow a player through both faces and a private Overworld return."""
    base = -(1 << 66)
    seconds = report.args.timeout

    def send(game, text, ticks=9):
        game.command(text)
        game.call("wait", ticks)

    def arrive(game, dim, goal=None):
        def loaded(row):
            check(row["screen"] not in ("title", "disconnected"), "Lost a spectating client")
            return (
                row["dimension"] == "minecraft:" + dim
                and row["screen"] == "playing"
                and row["chunks"]
                and not row["terrain_loading"]
                and row["position"] is not None
                and (
                    goal is None
                    or (row["global_y"] is not None and abs(Decimal(row["global_y"]) - goal) <= EPS)
                )
            )

        row = wait_for(dim, game.read_position, loaded, seconds)
        report.record("arrived", player=game.name, **row)
        return row

    def sample():
        guests = host.call("lan", "status")["guests"]
        out = {}
        for game in (actor, watcher):
            guest = next(g for g in guests if g["name"] == game.name)
            out[game.name] = {
                k: guest.get(k)
                for k in ("position", "origin_y", "global_y", "game_mode", "tracked")
            }
        out["camera"] = watcher.call("status")["player"].get("spectating")
        return out

    def followed(label):
        state = sample()
        a, b = (state[g.name] for g in (actor, watcher))
        report.record(label, **state)
        check(a["origin_y"] == b["origin_y"], "Spectator and actor in different windows")
        check(
            all(abs(x - y) < 0.1 for x, y in zip(a["position"], b["position"])),
            "Spectator stopped following the actor",
        )
        camera = state["camera"]
        check(camera and camera.get("position"), "Client lost the tracked camera")
        check(
            all(abs(x - y) < 0.1 for x, y in zip(a["position"], camera["position"])),
            "Client view does not follow the tracked player",
        )
        return state

    with connected(report, "first") as (host, actor, watcher):
        for g in (host, actor, watcher):
            send(g, "gamemode spectator")
        for rule in (
            "gamerule fall_damage false",
            "difficulty peaceful",
            "gamerule random_tick_speed 0",
        ):
            send(host, rule)
        send(host, "tp @s 0.5 100 0.5", 22)
        for i, g in enumerate((actor, watcher)):
            send(g, f"tp @s {i * 3}.5 {base + 110} 0.5", 26)
            arrive(g, "overworld", base + 110)
        send(actor, f"fill -4 {base + 110} -4 4 {base + 265} 4 air")
        for y in [109, 266]:
            send(actor, f"fill -4 {base + y} -4 4 {base + y} 4 stone")
        send(actor, f"setblock 0 {base + 209} 0 stone")
        send(actor, f"tp @s 0.5 {base + 210} 0.5", 16)
        send(actor, "gamemode survival", 18)
        before = arrive(actor, "overworld", base + 210)
        check(int(before["origin_y"]) == base, "Unexpected initial phase")
        send(watcher, f"spectate {actor.name}", 28)
        initial = followed("watching")
        send(actor, "effect give @s minecraft:levitation 20 13 true", 75)
        send(actor, f"setblock 0 {base + 209} 0 air", 28)
        top = followed("risen")
        check(Decimal(top[actor.name]["global_y"]) > base + 261, "Actor did not rise")
        check(int(top[actor.name]["origin_y"]) != base, "No upward crossing")
        send(actor, "effect clear @s", 90)
        arrive(actor, "overworld", base + 110)
        actor.call("wait", 20)
        bottom = followed("fallen")
        check(
            int(bottom[actor.name]["origin_y"]) < int(top[actor.name]["origin_y"]),
            "No downward crossing",
        )
        check(
            initial["camera"]["id"] == top["camera"]["id"] == bottom["camera"]["id"],
            "A different target acquired the camera",
        )
        send(watcher, "tp @s 1.5 1124 0.5", 28)
        arrive(watcher, "overworld", 1124)
        check(sample()["camera"] is None, "Direct jump left the camera attached")
        send(watcher, "fill -4 1123 -4 4 1123 4 stone")
        send(watcher, "setblock 3 1124 0 gold_block")
        report.data["stages"]["watch"] = "passed"
        send(actor, "gamemode spectator")
        for i, g in enumerate((actor, watcher)):
            send(g, f"execute in minecraft:the_nether run tp @s {i * 3}.5 150 0.5", 28)
            arrive(g, "the_nether")
        send(actor, "fill -4 149 -4 4 149 4 stone")
        send(actor, "gamemode creative")
        send(watcher, f"spectate {actor.name}", 28)
        followed("watching-nether")
        send(actor, "execute in minecraft:overworld run tp @s 0.5 1124 0.5", 35)
        a = arrive(actor, "overworld", 1124)
        b = arrive(watcher, "overworld", 1124)
        for client, row in [(actor, a), (watcher, b)]:
            marker = client.call("block", 3, 1124 - int(row["origin_y"]), 0)
            check(marker["block"] == "minecraft:gold_block", "Lost the return marker")
        check(int(a["origin_y"]) == int(b["origin_y"]) != 0, "Wrong private return slot")
        check(sample()["camera"] is None, "Camera should release after a dimension change")
        arrive(host, "overworld", 100)
        report.data["stages"]["watch-return"] = "passed"


def sleep_across_windows(report):
    """Require one vote across two windows and wake each player beside their own bed."""

    def send(game, text, ticks=8):
        game.command(text)
        game.call("wait", ticks)

    def snapshot(game):
        state = game.call("state")
        row = game.read_position()
        return {
            "sleeping": state.get("sleeping"),
            "clock": state["time"]["time_of_day"],
            "origin": int(row["origin_y"]),
            "global_y": row["global_y"],
        }

    def observe(label):
        a, b = snapshot(host), snapshot(peer)
        report.record(label, host=a, peer=b)
        return a, b

    def bed(game, y):
        return [1, y - int(game.read_position()["origin_y"]), 2]

    def prepare(game, y):
        send(game, f"tp @s 0.5 {y} 0.5 0 5", 25)
        wait_for(
            "bed placement",
            game.read_position,
            lambda r: (
                r["global_y"]
                and abs(float(r["global_y"]) - y) < 0.05
                and r["chunks"]
                and not r["terrain_loading"]
            ),
            game.args.timeout,
        )
        send(game, "fill ~-3 ~-1 ~-3 ~3 ~-1 ~4 stone")
        send(game, "fill ~-3 ~ ~-3 ~3 ~5 ~4 air")
        send(game, "setblock ~ ~ ~2 red_bed[facing=east,part=foot] strict")
        send(game, "setblock ~1 ~ ~2 red_bed[facing=east,part=head] strict")
        send(game, "gamemode survival", 16)
        check(game.call("block", *bed(game, y))["block"] == "minecraft:red_bed", "Missing bed")

    def sleep_in(game, y):
        target = bed(game, y)
        game.call("interact", *target)
        game.call("wait", 12)
        check(snapshot(game)["sleeping"] == target, "Sleeper did not lie in the expected bed")

    def dawn(label, low):
        host.call("wait", 133)
        a, b = observe(label)
        check(
            all(s["sleeping"] is None and s["clock"] < 1200 for s in (a, b)),
            f"No shared dawn at {label}",
        )
        for game, y in ((host, low), (peer, 1124)):
            send(game, f"setblock 3 {y} 2 redstone_block")
            send(
                game,
                f"execute if block 1 {y} 2 red_bed[occupied=false] run setblock 3 {y} 2 emerald_block",
            )
            local = bed(game, y)[1]
            check(
                game.call("block", 3, local, 2)["block"] == "minecraft:emerald_block",
                f"Bed still occupied at {y}",
            )

    with connected(report, "first") as (host, peer):
        send(host, "difficulty peaceful")
        send(host, "gamerule players_sleeping_percentage 100")
        for game in (host, peer):
            send(game, "gamemode spectator")
        prepare(peer, 1124)
        prepare(host, 100)
        send(host, "time set midnight", 18)
        a, b = observe("night")
        check(
            a["origin"] != b["origin"] and a["clock"] >= 18000,
            "Expected two occupied windows at midnight",
        )
        sleep_in(peer, 1124)
        host.call("wait", 127)
        a, b = observe("waited")
        check(
            b["sleeping"] == bed(peer, 1124)
            and a["sleeping"] is None
            and all(13000 < s["clock"] < 23000 for s in (a, b)),
            "Skipped the night with only one of two sleepers",
        )
        sleep_in(host, 100)
        dawn("both-asleep", 100)
        send(host, "gamerule players_sleeping_percentage 50")
        send(host, "time set midnight", 18)
        sleep_in(host, 100)
        dawn("half-asleep", 100)
        # Keep the night active while the other body enters a new frame.
        # A count over 100% prevents a lone Survival player ending it.
        send(host, "gamerule players_sleeping_percentage 101")
        send(host, "time set midnight", 18)
        sleep_in(peer, 1124)
        before = snapshot(peer)
        send(host, "gamemode spectator")
        prepare(host, 1384)
        host.call("wait", 35)
        a, b = observe("regrouped")
        check(
            a["origin"] == b["origin"] and b["origin"] != before["origin"],
            "Sleeper kept its old window",
        )
        check(b["sleeping"] == bed(peer, 1124), "Bed did not follow the sleeper")
        send(host, "gamerule players_sleeping_percentage 100")
        sleep_in(host, 1384)
        dawn("after-move", 1384)
        report.data["stages"]["shared-sleep"] = "passed"


def skybox(report):
    """A saved roof shields both cameras at the same physical heights."""
    try:
        from PIL import Image, ImageStat
    except ImportError as err:
        raise Failure("The skybox scenario needs Pillow for reading PNGs") from err

    # The last unblocked source plane sits at 2^300 - 1818. Both probes
    # are in clear air, beyond the fog distance from any surface or cloud.
    lower, upper = str(SKY_BASE - 2304), str(SKY_BASE + 768)
    probes = (lower, upper)

    def observe(pair, label, targets):
        for game, y in zip(pair, targets):
            game.command(f"tp @s {game.x} {y} 0.5 0 0")
            game.call("wait", 5)
        rows = positions(pair, label, targets)
        for game, y, row in zip(pair, targets, rows):
            game.call("wait", 25)
            local = int(y) - int(row["origin_y"])
            x = int(game.x)
            light = game.call("light", x, local, 0, x, local + 3, 0)["sky"]
            path = report.args.out / f"{label}-{game.name}.png"
            game.call("screenshot", path, timeout=60)
            with Image.open(path) as image:
                w, h = image.size
                sample = image.crop((w // 4, h // 4, 3 * w // 4, h // 2))
                median = ImageStat.Stat(sample.convert("L")).median[0]
            report.record(
                "camera", step=label, player=game.name, light=light, luma=median, file=path.name
            )
            lit = y == lower
            check(set(light) == ({"f"} if lit else {"0"}), f"{path.name}: skylight {light}")
            check(median > 80 if lit else median < 40, f"{path.name}: sky brightness {median}")

    for run in ("first", "restart"):
        with connected(report, run) as pair:
            for game in pair:
                game.command("gamemode spectator")
                game.call("wait", 8)
                game.call("lod-distance", 0)
            for line in ("time set 6000", "gamerule advance_time false", "weather clear"):
                pair[0].command(line)
            if run == "first":
                observe(pair, "separate", probes)
                observe(pair, "swapped", probes[::-1])
                observe(pair, "together", (upper, upper))
            else:
                observe(pair, "reopened", (upper, upper))
                observe(pair, "sunlit", (lower, lower))
    report.data["stages"]["skybox"] = "passed"


def lighting(report):
    """An edit hundreds of blocks overhead must change the lower client's sky."""
    # Both probes are above the first island envelope, below the same sky
    # plane. Verify the server actually selected disjoint windows.
    targets = ("408", "896")

    def sample(pair, label, expected, upper=targets[1]):
        low = pair[0]
        state = positions(pair, label + "-positions", (targets[0], upper))
        y = 408 - int(state[0]["origin_y"])
        width = report.args.window_height
        end = 128 + width // 2
        check(end - width <= y < end, "sky probe outside the lower frame")
        check(896 - int(state[0]["origin_y"]) >= end, "roof is local")

        def read():
            return {
                str(height): low.call("light", 0, height, 0, 0, height, 0)["sky"]
                for height in (y, end - 1)
            }

        start = time.monotonic()
        result = wait_for(label, read, lambda r: set(r.values()) == {expected}, report.args.timeout)
        low.call("wait", 12)
        stable = read()
        check(set(stable.values()) == {expected}, f"{label}: reverted to {stable}")
        check(low.snapshot()["origin_y"] == state[0]["origin_y"], "sky probe changed frame")
        report.record(
            label, light=result, stable=stable, elapsed=round(time.monotonic() - start, 3)
        )

    def roof(pair, block):
        # Every path from the edge to the center is longer than light range.
        high = pair[1]
        high.command(f"fill -16 896 -16 16 896 16 minecraft:{block}")
        markers((high,), [(896, block)])

    with connected(report, "first") as pair:
        for game in pair:
            game.command("gamemode spectator")
            wait_for(
                game.name + " spectator",
                lambda game=game: game.call("state").get("gamemode"),
                lambda mode: mode == "spectator",
                game.args.timeout,
            )
        travel(pair, targets, "under-same-sky")
        sample(pair, "clear", "f")
        roof(pair, "stone")
        report.stage("live-shadow", pair, lambda: sample(pair, "shadow", "0"))
        pair[0].call("save", timeout=120)
    with connected(report, "restart") as pair:
        positions(pair, "recover-roof", targets)
        markers((pair[1],), [(896, "stone")])
        report.stage("saved-shadow", pair, lambda: sample(pair, "persisted", "0"))
        roof(pair, "air")
        report.stage("live-sun", pair, lambda: sample(pair, "daylight", "f"))
        roof(pair, "tinted_glass")
        report.stage("tinted-shadow", pair, lambda: sample(pair, "tinted", "0"))
        pair[1].command("setblock 0 896 0 glass")
        report.stage("skylight", pair, lambda: sample(pair, "one-lane", "f"))
        pair[1].command("setblock 0 896 0 oak_slab[type=bottom,waterlogged=true]")
        report.stage("closed-skylight", pair, lambda: sample(pair, "waterlogged-slab", "0"))
        roof(pair, "glass")
        report.stage("glass-sun", pair, lambda: sample(pair, "through-glass", "f"))
        travel(pair, ("-760", targets[1]), "retire-lower")
        travel(pair, targets, "reload-lower")
        report.stage("returned-sun", pair, lambda: sample(pair, "reloaded", "f"))
        # Retire the upper owner immediately. The lower owner must not
        # forget a freshly placed roof or revive a deleted one from disk.
        away = str(2**65)
        for block, sky in (("stone", "0"), ("air", "f")):
            pair[1].command(f"fill -16 896 -16 16 896 16 minecraft:{block}")
            pair[1].teleport(away)
            label = "retired-" + block
            report.stage(
                label, pair, lambda label=label, sky=sky: sample(pair, label + "-roof", sky, away)
            )
            pair[1].teleport(targets[1])
            positions(pair, "readmit-upper-" + block, targets)
            markers((pair[1],), [(896, block)])
            sample(pair, "readmitted-" + block, sky)

        # Air and glass have identical direct sky light. A weather-only
        # edit from the other writer still has to reach the lower player.
        low = pair[0]
        for command in (
            "gamerule random_tick_speed 0",
            "setblock 0 407 0 smooth_stone",
            "fillbiome -4 404 -4 3 415 3 minecraft:plains",
            "gamemode creative",
            "item replace entity @s weapon.mainhand with minecraft:trident",
            "enchant @s minecraft:riptide 3",
            "weather rain 12000",
        ):
            low.command(command)
            low.call("wait", 8)
        low.call("wait", 112)
        for index, block in enumerate(("air", "glass", "air")):
            if index:
                roof(pair, block)
            low.call("wait", 50)
            sample(pair, f"weather-sun-{index}", "f")
            check(low.call("status")["weather"]["raining"], "lost the test storm")
            low.call("mouse", "right", "down")
            try:
                low.call("wait", 4)
                client = bool(low.call("status")["using"])
                players = low.call("lan", "status")["guests"]
                guest = next(g for g in players if g.get("name") == low.name)
                server = bool(guest["using"])
                # Switching items cancels the charge without launching.
                low.call("key", "2", "tap")
            finally:
                low.call("mouse", "right", "up")
            low.call("wait", 8)
            low.call("key", "1", "tap")
            low.call("wait", 8)
            report.record("live-rain", upper=block, client=client, server=server)
            check(client == server == (block == "air"), "incorrect shelter under " + block)


def gravity(report):
    """Exercise a cover which used to put a player's support outside the simulation."""
    root = 1 << 66
    sites = [
        (root + i, block)
        for i, block in zip(
            [-192, -64, 64, 192, 320],
            ["gold_block", "lapis_block", "iron_block", "diamond_block", "emerald_block"],
        )
    ]
    goals = [str(y) for y, _ in sites]
    floor = sites[0][0] - 1

    def mode(game, name):
        game.command(f"gamemode {name}")
        wait_for(
            game.name + " " + name,
            lambda: game.call("state")["gamemode"],
            lambda active: active == name,
            game.args.timeout,
        )

    def verify(players, stage):
        rows = positions(players, stage, goals)
        origins = [int(row["origin_y"]) for row in rows]
        physical = sorted(set(origins))
        check(all(b - a >= 640 for a, b in itertools.pairwise(physical)), str(physical))
        margins = [min(y - o + 192, o + 447 - y) for (y, _), o in zip(sites, origins)]
        report.record(stage + "-coverage", origins=[str(o) for o in origins], margins=margins)
        check(min(margins) == 63, f"lost clearance {margins}")
        check(
            players[0].call("block", 0, floor - origins[0], 0)["block"]
            == "minecraft:emerald_block",
            "support hidden or lost",
        )

    def stand(host, stage):
        samples = []
        for _ in range(21):
            host.call("wait", 5)
            st = host.call("status")["player"]
            samples.append([st["origin_y"], st["global_y"], st["on_ground"], st["health"]])
        report.record(stage, samples=samples, expected=goals[0])
        check(
            all(abs(Decimal(y) - Decimal(goals[0])) < EPS and hp == 20 for _, y, _, hp in samples),
            "moved through floor",
        )
        check(samples[-1][2], "no ground collision")

    with connected(report, "first") as players:
        for game in players:
            mode(game, "spectator")
        host = players[0]
        host.teleport(str(floor + 5))
        positions([host], "prepared", [str(floor + 5)])
        host.command(f"fill -2 {floor} -2 2 {floor} 2 emerald_block")
        host.command(f"fill -2 {floor + 1} -2 2 {floor + 5} 2 air")
        host.call("wait", 15)
        support = host.call("block", 0, floor - int(host.snapshot()["origin_y"]), 0)
        check(support["block"] == "minecraft:emerald_block", str(support))
        report.record("support", absolute=str(floor), support=support)
        host.call("save", timeout=120)
        travel(players, goals, "five-arrived")
        verify(players, "before-gravity")
        for game, (y, block) in zip(players, sites):
            game.write(y, block)
        markers(players, sites)
        mode(host, "survival")
        stand(host, "five-stand")
        host.command("tp @s ~ ~ ~ 0 59")
        host.call("wait", 10)
        host.capture("support")
        report.data["stages"]["five-stand"] = "passed"
        mode(host, "spectator")
        host.move("shift")
        new_y = Decimal(host.snapshot()["global_y"])
        moved = Decimal(goals[0]) - new_y
        report.record("stepped-through", distance=str(moved), position=str(new_y))
        check(moved > 1, "movement did not cross the lower edge")
        host.teleport(goals[0])
        verify(players, "after-walk")
        markers(players, sites)
        mode(host, "survival")
        host.call("wait", 10)
        host.call("save", timeout=120)
        report.data["stages"]["five-movement"] = "passed"
    with connected(report, "restart") as players:
        verify(players, "after-restart")
        check(players[0].call("state")["gamemode"] == "survival", "lost survival mode")
        stand(players[0], "second-stand")
        markers(players, sites)
        report.data["stages"]["five-persistence"] = "passed"
        mode(players[0], "spectator")
        reunite = [str(root + 85 + i) for i in range(5)]
        travel(players, reunite, "shared")
        rows = positions(players, "shared-read", reunite)
        check(len({row["origin_y"] for row in rows}) == 1, "missing common window")
        players[4].write(root + 88, "amethyst_block")
        markers(players, [(root + 88, "amethyst_block")] * 5)
        report.data["stages"]["five-shared-edit"] = "passed"


def tower(report):
    """Four native clients occupy disjoint, constrained and shared frames."""
    base = 2**66
    far = (2**65, -(2**66), 2**127, -(2**145))
    heights = tuple(f"{y}.125" for y in far)
    sites = tuple(zip(far, ("gold_block", "lapis_block", "iron_block", "diamond_block")))

    def verify(pair, targets, step, guaranteed=0):
        states = positions(pair, step, targets)
        origins = [int(row["origin_y"]) for row in states]
        width = report.args.window_height
        low = 128 - width // 2
        margin = min(
            min(y - origin - low, origin + low + width - 1 - y)
            for y, origin in zip((math.floor(Decimal(t)) for t in targets), origins)
        )
        unique = sorted(set(origins))
        check(all(b - a >= width for a, b in itertools.pairwise(unique)), "writers overlap")
        check(margin >= guaranteed, f"minimum margin {margin} below {guaranteed}")
        report.record(step + "-coverage", windows=len(unique), minimum_margin=margin)
        return len(unique)

    with connected(report, "first") as pair:
        for game in pair:
            game.command("gamemode spectator")
            wait_for(
                game.name + " spectator",
                lambda game=game: game.call("state").get("gamemode"),
                lambda mode: mode == "spectator",
                game.args.timeout,
            )
        travel(pair, heights, "distant")
        check(verify(pair, heights, "independent") == 4, "four windows expected")
        for game, (y, block) in zip(pair, sites):
            game.write(y, block)
        markers(pair, sites)
        pair[0].call("save", timeout=120)
        report.data["stages"]["four-writers"] = "passed"
    with connected(report, "restart") as pair:
        check(verify(pair, heights, "after-restart") == 4, "missing independent window")
        markers(pair, sites)
        report.data["stages"]["four-restarts"] = "passed"
        # Tight example for the 640-block layout. A legal cover exists with
        # 72 blocks on each side of every player, but 73 is impossible.
        crowded = tuple(str(base + dy) for dy in (72, 232, 392, 552))
        travel(pair, crowded, "constrained")
        verify(pair, crowded, "tower", 72 if report.args.window_height == 640 else 0)
        for game, target, (_, block) in zip(pair, crowded, sites):
            game.write(int(target), block)
        markers(pair, [(int(y), b) for y, (_, b) in zip(crowded, sites)])
        report.data["stages"]["constrained-edits"] = "passed"
        same = tuple(str(base + 90 + i) for i in range(4))
        travel(pair, same, "reunited")
        check(verify(pair, same, "single-owner") == 1, "expected one shared writer")
        for i, game in enumerate(pair):
            block = sites[i][1]
            game.write(base + 91, block)
            markers(pair, [(base + 91, block)] * 4)
        report.data["stages"]["shared-edits"] = "passed"
        travel(pair, heights, "return-to-markers")
        markers(pair, sites)
        report.data["stages"]["slot-reuse"] = "passed"


def stability(report):
    """One player at a barrel while a second crosses a placement tie by a few blocks."""
    with connected(report, "first") as pair:
        host, peer = pair
        prepare(pair)
        travel(pair, ("80", "398.5"), "tie")
        host.command("fill -1 79 -1 1 79 1 stone")
        host.command("fill -1 80 -1 1 83 1 air")
        host.write(80, "barrel")
        host.command("item replace block 1 80 0 container.0 with minecraft:diamond 7")
        host.command("gamemode survival")
        host.call("wait", 24)
        before = positions(pair, "at-barrel", ("80", "398.5"))
        markers(pair, [(80, "barrel")] * 2)
        host.call("interact", 1, 80 - int(before[0]["origin_y"]), 0)
        host.call("wait", 8)

        def contents():
            return any(
                slot.get("slot") == 300
                and slot.get("item") == "minecraft:diamond"
                and slot.get("count") == 7
                for slot in host.call("screen").get("slots", [])
            )

        check(contents(), "Could not open the barrel before the peer moved")
        samples = []
        for i, key in enumerate(("space", "shift", "space", "shift")):
            peer.move(key)
            rows = [g.snapshot() for g in pair]
            y = Decimal(rows[1]["global_y"])
            check(Decimal(rows[0]["global_y"]) == 80, "Stationary player moved")
            check((y >= 401) == (key == "space"), f"Peer missed the tie on {key} at {y}")
            sample = {
                "key": key,
                "height": str(y),
                "origins": [row["origin_y"] for row in rows],
                "barrel_open": contents(),
                "chunks": [row["chunks"] for row in rows],
            }
            samples.append(sample)
            report.record("cross-tie", **sample)
            if i == 0 and not report.args.no_screenshots:
                host.call("screenshot", report.args.out / "barrel.png")
        initial = [row["origin_y"] for row in before]
        stable = all(s["barrel_open"] and s["origins"] == initial for s in samples)
        if contents():
            host.call("key", "esc", "tap")
        # Beyond the tie, a genuine separation must still proceed. Return
        # under keyboard input and verify the shared writer becomes visible.
        peer.call("key", "space", "down")
        try:
            peer.call("wait", 82)
        finally:
            peer.call("key", "space", "up")
        peer.call("wait", 25)
        split = [g.snapshot() for g in pair]
        report.record("beyond-tie", states=split)
        check(split[0]["origin_y"] != split[1]["origin_y"], "No split on a long ascent")
        peer.call("key", "shift", "down")
        try:
            peer.call("wait", 149)
        finally:
            peer.call("key", "shift", "up")
        peer.call("wait", 25)
        back = [g.snapshot() for g in pair]
        report.record("rejoin", states=back)
        check(back[0]["origin_y"] == back[1]["origin_y"], "Players stayed separated")
        markers(pair, [(80, "barrel")] * 2)
        check(stable, "Small movements changed the stationary player's window or closed the barrel")
        report.data["stages"]["stable-near-tie"] = "passed"


def redirects(report):
    """The same local block coordinates belong to two independent writers."""
    y = 85
    high = HEIGHT + y
    layers = (y, high)
    targets = (str(y), str(high))

    def matching_sites(rows, sites):
        local = [layer - int(row["origin_y"]) for row, layer in zip(rows, sites)]
        check(local[0] == local[1], f"Expected identical local block coordinates, got {local}")
        return local[0]

    def diamonds(pair):
        return [game.call("inventory")["counts"].get("minecraft:diamond", 0) for game in pair]

    def barrels(pair, sites, stage, *, withdraw=False):
        rows = positions(pair, stage + "-positions", tuple(map(str, sites)))
        local = matching_sites(rows, sites)
        markers(pair, [(layer, "barrel") for layer in sites])
        for client in pair:
            client.call("interact", 1, local, 0)
            client.call("wait-for", "screen", "container", "--timeout", 10)

        def contents(client):
            # A second stack distinguishes an empty first slot from a menu
            # still waiting for its contents, and identifies the writer.
            slots = {
                s["slot"]: s
                for s in client.call("screen").get("slots", [])
                if 300 <= s.get("slot", 0) < 327
            }
            if 300 not in slots or slots.get(301, {}).get("item") != "minecraft:emerald":
                return None
            check(
                slots[300].get("item") in (None, "minecraft:diamond")
                and not any(s.get("item") for i, s in slots.items() if i > 301),
                f"{client.name}: unexpected barrel contents",
            )
            return slots[300].get("count", 0), slots[301]["count"]

        def inspect(label, expected):
            stacks = wait_for(
                label,
                lambda: [contents(game) for game in pair],
                lambda actual: actual == expected,
                report.args.timeout,
            )
            report.record(
                label, diamond_counts=[s[0] for s in stacks], emeralds=[s[1] for s in stacks]
            )

        expected = [(1, 7) if layer == y else (0, 9) for layer in sites]
        if withdraw:
            inspect("callback", [(1, 7), (9, 9)])
            pair[1].call("click-slot", 300, "shift")
        inspect(stage, expected)
        for client in pair:
            client.call("key", "esc", "tap")
            client.call("wait", 8)
        held = diamonds(pair)
        report.record(stage + "-inventory", carried=held)
        check(held == [0, 9], f"Wrong owner of the withdrawn stack: {held}")

    with connected(report, "first") as pair:
        host, peer = pair
        prepare(pair)
        matching_sites(travel(pair, targets, "redirect-targets"), layers)
        wrong = []
        for who, target, pitch in [(host, peer, -90), (peer, host, 90)]:
            # The players have equal local Y. In the global world each
            # observer is looking almost exactly up or down at the other.
            for command in [
                f"tp @s ~ ~ ~ facing entity {target.name} feet",
                f"rotate @s facing entity {target.name} eyes",
                f"execute facing entity {target.name} feet run tp @s ~ ~ ~ ~ ~",
            ]:
                who.call("look", 0, 0)
                who.call("wait", 5)
                who.command(command)
                who.call("wait", 10)
                state = who.call("status")
                report.record(
                    "aim", observer=who.name, command=command, pitch=state["pitch"], expected=pitch
                )
                if abs(state["pitch"] - pitch) > 0.01:
                    wrong.append(command)
        cases = [
            (host, f"at {peer.name} run setblock 1 {y} 0 gold_block", None, "lapis_block"),
            (
                peer,
                f"in minecraft:overworld run setblock 1 {high} 0 gold_block",
                "diamond_block",
                "gold_block",
            ),
            (host, f"at {peer.name} run setblock 1 ~ 0 gold_block", "diamond_block", "gold_block"),
            (peer, f"at {host.name} run setblock 1 {high} 0 gold_block", "diamond_block", None),
            (
                host,
                f"positioned as {peer.name} run setblock 1 ~ 0 gold_block",
                "diamond_block",
                "gold_block",
            ),
            (
                peer,
                f"if dimension minecraft:overworld run setblock 1 {high} 0 gold_block",
                "diamond_block",
                "gold_block",
            ),
        ]
        for actor, command, low_expected, high_expected in cases:
            host.write(y, "diamond_block")
            peer.write(high, "lapis_block")
            markers(pair, [(y, "diamond_block"), (high, "lapis_block")])
            actor.command("execute " + command)
            actor.call("wait", 20)
            reads = [host.probe(y), peer.probe(high)]
            check(all(r["loaded"] and r["stable"] for r in reads), "Unstable block probe")
            blocks = [r["block"].removeprefix("minecraft:") for r in reads]
            expected = (low_expected, high_expected)
            correct = all(
                actual == want if want is not None else actual in (initial, "gold_block")
                for actual, want, initial in zip(blocks, expected, ("diamond_block", "lapis_block"))
            )
            report.record("redirect", command=command, reads=reads, correct=correct)
            if not correct:
                wrong.append(command)
        # Both public dimension arguments must select the caller's writer.
        for client, layer, material in [(host, y, "diamond_block"), (peer, high, "lapis_block")]:
            client.write(layer, material)
            client.command(f"setblock 2 {layer} 0 redstone_block")
            client.call("wait", 8)
        markers(pair, [(y, "diamond_block"), (high, "lapis_block")])
        peer.command(
            f"clone from minecraft:overworld 1 {high} 0 1 {high} 0 "
            f"to minecraft:overworld 2 {high} 0"
        )
        peer.call("wait", 16)
        cloned = [
            who.call("block", 2, h - int(who.snapshot()["origin_y"]), 0)["block"]
            for who, h in zip(pair, (y, high))
        ]
        report.record("clone", blocks=cloned)
        if cloned != ["minecraft:redstone_block", "minecraft:lapis_block"]:
            wrong.append("clone")

        # Store captures a callback target *before* the later execute at.
        # Distinct inventory contents let us verify the actual save owner.
        for client, layer, count in [(host, y, 7), (peer, high, 9)]:
            client.command(f"fill -1 {layer - 1} -1 4 {layer - 1} 1 stone")
            client.command(f"fill -1 {layer} -1 4 {layer + 2} 1 air")
            client.write(layer, "barrel")
            client.command(
                f"item replace block 1 {layer} 0 container.0 with minecraft:diamond {count}"
            )
            client.command(
                f"item replace block 1 {layer} 0 container.1 with minecraft:emerald {count}"
            )
            client.call("wait", 12)
        markers(pair, [(y, "barrel"), (high, "barrel")])
        host.command(
            f"execute store success block 1 {y} 0 Items[0].count int 1 "
            f"at {peer.name} run setblock 2 ~ 0 gold_block"
        )
        host.call("wait", 16)
        for client in pair:
            client.command("gamemode creative")
            client.call("wait", 8)
        check(diamonds(pair) == [0, 0], "Expected fresh inventories")
        barrels(pair, layers, "withdrawal", withdraw=True)
        # A command block has no player entity. Its local position still
        # belongs to the active upper writer, even for a relative teleport.
        peer.command("gamemode spectator")
        host.command("gamerule command_blocks_work true")
        peer.call("wait", 6)
        peer.command(f"setblock 4 {high} 0 air")
        peer.command(
            f'setblock 3 {high} 0 minecraft:command_block{{Command:"tp {peer.name} ~ ~2 ~"}}'
        )
        peer.call("wait", 6)
        peer.command(f"setblock 4 {high} 0 redstone_block")
        peer.call("wait", 32)
        actor = peer.snapshot()
        report.record("block-source", player=actor)
        if Decimal(actor["global_y"]) != Decimal(f"{high + 2}.5"):
            wrong.append("command block relative teleport")
        check(not wrong, f"Incorrect cross-window commands for {wrong}")
        report.data["stages"]["command-origins"] = "passed"
        # Restore the guest's standing space before saving the two sites.
        peer.command(f"setblock 3 {high} 0 air")
        peer.teleport(str(high))
        positions(pair, "before-save", targets)
        peer.command("gamemode creative")
        peer.call("wait", 8)
        host.call("save", timeout=120)

    with connected(report, "restart") as pair:
        # No movement, inventory commands or marker repair before the first read.
        barrels(pair, layers, "reopened")
        for client in pair:
            client.command("gamemode spectator")
            client.call("wait", 8)
        travel(pair, targets[::-1], "exchange-sites")
        for client in pair:
            client.command("gamemode creative")
            client.call("wait", 8)
        barrels(pair, layers[::-1], "swapped")
        report.data["stages"]["barrel-ownership"] = "passed"


def visibility(report):
    """Inspect every fixed-clock native frame without waiting for meshes at a shift."""
    try:
        from PIL import Image
    except ImportError as err:
        raise Failure("The visibility scenario needs Pillow for reading PNGs") from err

    def coverage(path, channel):
        with Image.open(path) as image:
            check(image.size == (960, 540), "Unexpected export dimensions")
            pixels = image.convert("RGB")
            visible = 0
            for y in range(250, 290):
                for x in range(460, 500):
                    red, green, blue = pixels.getpixel((x, y))
                    primary, other = (red, blue) if channel == "red" else (blue, red)
                    second = max(other, green)
                    visible += primary > second + 22 and primary > 1.45 * second
            return visible / 1600

    with launch(report, "first") as game:

        def pose(y, pitch=0):
            game.command(f"tp @s 0.5 {y} 0.5 0 {pitch}")
            game.call("wait", 26)
            game.call("wait-for", "loaded", "--timeout", 100, timeout=110)
            p = game.snapshot()
            check(Decimal(p["global_y"]) == Decimal(str(y)), f"Wrong camera height at {y}")
            return p

        def key_state(key, action):
            # The integrated server may still be finishing the first held tick.
            for attempt in range(8):
                try:
                    game.call("key", key, action)
                    return
                except Failure as err:
                    if attempt == 7 or "control rejected" not in str(err):
                        raise
                    time.sleep(0.12)

        for command in [
            "gamemode spectator",
            "effect give @s night_vision 1800 0 true",
            "weather clear",
            "time set noon",
        ]:
            game.command(command)
            game.call("wait", 5)
        for base, y, color in [(2048, 2116, "red"), (1792, 1724, "blue")]:
            p = pose(base)
            game.command(f"fill -18 {y} -18 18 {y} 18 {color}_concrete")
            game.call("wait", 20)
            block = game.call("block", 0, y - int(p["origin_y"]), 0)
            check(block["block"] == f"minecraft:{color}_concrete", f"Missing {color} platform")
        game.call("save", timeout=90)
        game.call("key", "f1", "tap")
        for label, key, pitch, y, finish, color in [
            ("Up", "space", -90, 2014.5, 1920, "red"),
            ("Down", "shift", 90, 1825.5, 1664, "blue"),
        ]:
            pose(1920)
            start = pose(y, pitch)
            check(start["origin_y"] == "1792", f"Unexpected starting window for {label}")
            seq = game.call("events", "--limit", 1)["last"]
            n = 66
            export = game.call(
                "export",
                "start",
                label,
                "--size",
                "960x540",
                "--fps",
                30,
                "--frames",
                n,
                "--hold",
                "--no-settle",
                timeout=65,
            )
            check(export["active"] and export["held"], "Could not start fixed-clock export")
            key_state(key, "down")
            try:
                game.call("export", "step", n, timeout=90)
                game.call(
                    "wait-for", "event", "export", "--since", seq, "--timeout", 180, timeout=195
                )
            finally:
                key_state(key, "up")
            end = game.snapshot()
            check(end["origin_y"] == str(finish), f"Did not cross the expected boundary on {label}")
            folder = game.game / "exports" / label
            meta = json.loads((folder / "export.json").read_text(encoding="utf8"))
            check(meta["state"] == "finished" and meta["frames_written"] == n, "Incomplete export")
            scores = [coverage(folder / f"frame_{i:06d}.png", color) for i in range(n)]
            visible = sum(fraction >= 0.99 for fraction in scores)
            report.record(
                label, start=start, finish=end, visible=visible, frames=n, coverage=scores
            )
            report.data["stages"][label] = "passed" if visible == n else "failed"


def vertical_visibility(report):
    """Read a distant deck as two native players join, edit and retire its writer."""
    try:
        from PIL import Image
    except ImportError as err:
        raise Failure("The vertical-visibility scenario needs Pillow for reading PNGs") from err

    base = (1 << 207) + 2048
    viewpoint = base + 390
    editor_y = base - 270
    opposite = -(1 << 207) - 2048
    unrelated = base + (1 << 20)

    def window(row):
        lower = int(row["origin_y"]) + row["window_min_y"]
        return lower, lower + row["window_height"]

    def editor_owns_deck(states):
        host_floor, _ = window(states[0])
        guest_floor, guest_ceiling = window(states[1])
        check(
            guest_floor <= base < base + 2 < guest_ceiling <= host_floor,
            f"Deck not in the guest's independent window at {[s['origin_y'] for s in states]}",
        )

    def move_guest(y, label):
        peer.teleport(y)
        return positions(pair, label, (str(viewpoint), str(y)))

    def verify_deck(game, label, expected):
        def read():
            row = game.snapshot()
            floor, ceiling = window(row)
            check(floor <= base < base + 2 < ceiling, f"{label}: deck outside {game.name}'s window")
            local = base + 2 - int(row["origin_y"])
            blocks = [game.call("block", x, local, 0) for x in (21, 2)]
            return [(block.get("block"), block.get("loaded")) for block in blocks]

        samples = wait_for(
            label,
            read,
            lambda rows: rows == [(f"minecraft:{kind}", True) for kind in expected],
            report.args.timeout,
        )
        report.record(label, player=game.name, coordinates=game.snapshot(), blocks=samples)

    def camera():
        status = host.call("status")
        player = status["player"]
        x, _, z = player["position"]
        pose = {k: player[k] for k in ("position", "global_y", "origin_y")}
        pose.update(yaw=status["yaw"], pitch=status["pitch"])
        check(
            abs(x - 0.5) < 0.001
            and abs(z - 0.5) < 0.001
            and Decimal(player["global_y"]) == viewpoint
            and abs(pose["yaw"]) < 0.001
            and abs(pose["pitch"] - 90) < 0.001,
            f"Host camera moved: {pose}",
        )
        check(
            int(player["origin_y"]) + player["window_min_y"] > base + 2,
            f"Deck entered the host's close terrain: {pose}",
        )
        return pose, status["lod"]

    def far_ready(lod):
        vertical = lod.get("vertical")
        return (
            lod["source"] == "integrated"
            and lod["target_tiles"] > 0
            and lod["sampled_target_tiles"] >= lod["target_tiles"]
            and (
                not vertical
                or (
                    vertical["ready"] + vertical["failed"] == vertical["target"]
                    and not vertical["pending"]
                )
            )
        )

    def capture(label, *, settled=True):
        if settled:
            wait_for(label + " terrain", lambda: camera()[1], far_ready, report.args.timeout)
            host.call("wait", 26)
        before, _ = camera()
        path = report.args.out / f"vertical-{label}.png"
        host.call("screenshot", path, timeout=60)
        pose, lod = camera()
        check(before == pose, f"Host changed frame while taking {label}")
        with Image.open(path) as image:
            check(image.size == (960, 540), f"{label}: unexpected capture size {image.size}")
            # A centered 144 px square contains the entire deck and excludes UI.
            center = image.convert("RGB").crop((408, 198, 552, 342))
            counts = dict.fromkeys(("red", "green", "blue"), 0)
            sums = {color: [0, 0] for color in counts}
            for index, (r, g, b) in enumerate(center.getdata()):
                if r > g + 17 and r > b + 3:
                    color = "red"
                elif g > r + 44 and g > b + 15:
                    color = "green"
                elif b > 1.45 * max(r, g) and b > max(r, g) + 22:
                    color = "blue"
                else:
                    continue
                counts[color] += 1
                sums[color][0] += index % center.width
                sums[color][1] += index // center.width
        centers = {
            color: [round(total / counts[color], 2) for total in sums[color]]
            for color in counts
            if counts[color]
        }
        report.record(label, file=path.name, pose=pose, lod=lod, pixels=counts, centers=centers)
        return counts, centers

    def unchanged(label, reference):
        pixels, centers = capture(label)
        expected, expected_centers = reference
        for color in ("red", "green"):
            check(
                pixels[color] >= expected[color] * 0.75
                and math.dist(centers[color], expected_centers[color]) <= 3,
                f"{label}: the {color} deck sample changed from {reference} to {(pixels, centers)}",
            )

    def old_pixels_gone(label, pixels):
        check(pixels["red"] < 10 and pixels["green"] < 10, f"{label}: old deck still visible {pixels}")

    def blue_deck(label, minimum):
        pixels, centers = capture(label)
        old_pixels_gone(label, pixels)
        check(
            pixels["blue"] >= minimum and math.dist(centers["blue"], (72, 72)) < 8,
            f"{label}: blue deck missing or displaced {pixels}",
        )

    with connected(report, "first") as pair:
        host, peer = pair
        for command in [
            "gamemode spectator",
            "time set 4700",
            "gamerule advance_time false",
            "weather clear",
            "effect give @s night_vision 1000 0 true",
        ]:
            host.command(command)
        peer.command("gamemode spectator")
        peer.teleport(opposite)
        host.command(f"tp @s 0.5 {base + 48} 0.5 0 90")
        positions(pair, "build-position", (str(base + 48), str(opposite)))
        host.command(f"fill -32 {base} -32 31 {base + 2} 31 red_concrete")
        host.command(f"fill -16 {base} -16 15 {base + 2} 15 emerald_block")
        verify_deck(host, "original-blocks", ("red_concrete", "emerald_block"))
        host.call("save", timeout=120)
        host.command(f"tp @s 0.5 {viewpoint} 0.5 0 90")
        positions(pair, "fixed-viewpoint", (str(viewpoint), str(opposite)))
        host.call("key", "f1", "tap")
        host.call("lod-distance", 40)

        reference = capture("published-opposite")
        original, centers = reference
        check(
            original["red"] >= 500
            and original["green"] >= 150
            and math.dist(centers["green"], (72, 72)) <= 8,
            f"Original deck is missing or displaced: {reference}",
        )
        together = move_guest(viewpoint, "guest-shares-window")
        check(together[0]["origin_y"] == together[1]["origin_y"], "Guest did not share the host window")
        unchanged("shared-window-view", reference)
        separated = move_guest(opposite, "guest-opposite-window")
        check(separated[0]["origin_y"] != separated[1]["origin_y"], "Guest stayed in host window")
        unchanged("opposite-window-view", reference)

        # A writer below the saved deck can occupy part of the same
        # 640-block view. Only that intersection should disappear.
        partial = move_guest(base - 608, "guest-below-deck")
        host_floor, _ = window(partial[0])
        _, guest_ceiling = window(partial[1])
        check(
            host_floor - 640 < guest_ceiling <= base < base + 2 < host_floor,
            f"Did not obtain a partial view of the deck band: {guest_ceiling} {host_floor}",
        )
        unchanged("partial-window-view", reference)

        editor_owns_deck(move_guest(editor_y, "guest-deck-window"))
        verify_deck(peer, "guest-before-edit", ("red_concrete", "emerald_block"))
        peer.command(f"fill -32 {base} -32 31 {base + 2} 31 blue_concrete")
        verify_deck(peer, "guest-blue-edit", ("blue_concrete", "blue_concrete"))
        editor_owns_deck([host.snapshot(), peer.snapshot()])
        old_pixels_gone("occupied-after-edit", capture("occupied-after-edit", settled=False)[0])
        old_pixels_gone("occupied-settled", capture("occupied-settled")[0])
        editor_owns_deck([host.snapshot(), peer.snapshot()])

        retired = move_guest(unrelated, "guest-left-deck-window")
        check(window(retired[1])[0] > viewpoint, "Guest's new writer still covers the deck")
        host.call("save", timeout=120)
        minimum_blue = (original["red"] + original["green"]) // 2
        blue_deck("retired-window-view", minimum_blue)

    with connected(report, "restart") as pair:
        host, peer = pair
        positions(pair, "reopened-positions", (str(viewpoint), str(unrelated)))
        host.call("key", "f1", "tap")
        host.call("lod-distance", 40)
        blue_deck("reopened-view", minimum_blue)
        editor_owns_deck(move_guest(editor_y, "reopened-deck-window"))
        verify_deck(peer, "reopened-blue-blocks", ("blue_concrete", "blue_concrete"))
    report.data["stages"]["vertical-visibility"] = "passed"


def far_frame(game, source, solid, label):
    """Wait for a full resample. Empty sky must retire every old solid tile."""

    def progress():
        state = game.call("status")
        lod = state["lod"]
        check(lod["source"] in ("none", source), f"Unexpected far source {lod['source']}")
        return lod

    def settled(lod):
        if source == "none":
            return not lod["target_tiles"] and not lod["resident_quads"]
        return (
            lod["source"] == source
            and lod["target_tiles"] > 0
            and lod["sampled_target_tiles"] == lod["target_tiles"]
            and not lod.get("has_reserve")
            and not lod.get("pending_upload")
            and bool(lod.get("presentable_quads", lod["resident_quads"])) == solid
        )

    game.call("wait", 15)
    try:
        wait_for(label, progress, settled, game.args.timeout)
    finally:
        game.report.record(label, player=game.name, coordinates=game.snapshot(), lod=progress())
    # A late reply cannot put the old surface back.
    game.call("wait", 15)
    check(settled(progress()), "Stale far tile after " + label)
    game.capture(label)


def far_terrain(report):
    # Use known empty gaps halfway between the 4096-block island layers.
    # The same X and Z still contain continental crust at the other height.
    with connected(report, "first") as pair:
        host, peer = pair
        prepare(pair)
        for game in pair:
            game.call("lod-distance", 16)
        far_frame(host, "integrated", True, "mainland")
        far_frame(peer, "none", False, "no-offer")
        high = f"{(1 << 207) + 2048}.125"
        deep = f"-{(1 << 207) - 128}.25"
        host.teleport(high)
        positions(pair, "above-peer", (high, NEAR[1]))
        far_frame(host, "integrated", False, "high-gap")
        far_frame(peer, "none", False, "peer-no-cache")
        host.teleport(deep)
        positions(pair, "below-peer", (deep, NEAR[1]))
        far_frame(host, "integrated", True, "low-caves")
        # Change the current slot before the previous height can resample.
        host.teleport(NEAR[0])
        host.call("wait", 3)
        host.teleport(high)
        positions(pair, "above-again", (high, NEAR[1]))
        far_frame(host, "integrated", False, "reused-gap")
        host.teleport(NEAR[0])
        positions(pair, "back-with-peer", NEAR)
        far_frame(host, "integrated", True, "reunited")
        host.call("lod-distance", 0)
        far_frame(host, "none", False, "disabled")
        report.data["stages"]["far-terrain"] = "passed"


def wide_anchors(report):
    """Real remote joins, private recovery and independent writers past one packet."""
    import random
    from decimal import localcontext

    # Decimal construction and subtraction of nearby origins remain exact.
    # Each dense prefix needs more than one custom payload.
    rng = random.Random(671233)
    high = "6" + "".join(str(rng.randrange(10)) for _ in range(20000))
    low = "-7" + "".join(str(rng.randrange(10)) for _ in range(20000))
    powers = report.args.scenario == "power-anchors"
    if powers:
        high, low = "#2^8388606", "#-2^8388606"
    expected = (high, low)
    marks = ("emerald_block", "iron_block")

    def command(game, cmd, ticks=9):
        game.call("command", cmd, timeout=120)
        game.call("wait", ticks)

    def reached(players, goals, label):
        def arrived(rows):
            if powers:
                return all(
                    ready(s) and s.get("power") == goal and Decimal(s["offset"]) == 0
                    for s, goal in zip(rows, goals)
                )
            return all(
                ready(row) and Decimal(row["global_y"]) == Decimal(target)
                for row, target in zip(rows, goals)
            )

        states = wait_for(
            label, lambda: [g.snapshot() for g in players], arrived, report.args.timeout
        )
        report.record(
            label,
            origins=[(s["power"], s["origin_offset"]) for s in states] if powers else None,
            origin_digits=None if powers else [len(s["origin_y"].lstrip("-")) for s in states],
            position=[s["position"] for s in states],
        )
        return states

    def jump(game, target):
        command(game, f"tp @s {game.x} {target} 0.5", 23)
        reached([game], [target], "arrived")

    def probe(game, block):
        here = game.snapshot()["position"]
        check(float(here[1]).is_integer(), "Expected a stationary player on a whole block")
        pos = [1, int(here[1]) - 1, 0]
        got = game.call("block", *pos)
        check(
            got.get("block") == "minecraft:" + block, f"{game.name} missing {block} at {pos}: {got}"
        )

    def support(game, block):
        for cmd in [
            "fill ~-6 ~ ~-2 ~6 ~5 ~2 air",
            "fill ~-6 ~-1 ~-2 ~6 ~-1 ~2 smooth_stone",
            f"setblock 1 ~-1 0 {block}",
        ]:
            command(game, cmd)
        probe(game, block)

    with localcontext() as ctx:
        ctx.prec = 20100
        with connected(report, "first") as (host, peer):
            pair = (host, peer)
            prepare(pair)
            for game, target, mark in zip(pair, expected, marks):
                jump(game, target)
                support(game, mark)
            reached(pair, expected, "opposite")
            tracking(pair, False)
            for game, mark in zip(pair, marks):
                probe(game, mark)
            command(peer, "spawnpoint @s ~ ~ ~")
            # Join the host, then die on that other long prefix.
            jump(peer, high)
            command(peer, "gamemode survival", 19)
            probe(peer, marks[0])
            command(peer, "kill @s", 34)
            check(peer.call("status")["screen"] == "dead", "Peer did not die")
            peer.call("click", "respawn")
            peer.call("wait", 46)
            reached(pair, expected, "private-respawn")
            for game, mark in zip(pair, marks):
                probe(game, mark)
                check(
                    game.call("status")["player"]["recovery_target"] is None,
                    "Exposed the wrong recovery target",
                )
            host.call("save", timeout=120)
        with connected(report, "restart") as (host, peer):
            pair = (host, peer)
            reached(pair, expected, "opposite-restart")
            for game, mark in zip(pair, marks):
                probe(game, mark)
            check(
                peer.call("status")["player"]["recovery_target"] is None,
                "Distant death became local",
            )
            command(peer, "gamemode spectator")
            jump(peer, high)
            tracking(pair, True)
            owner = peer.call("status")["player"]
            actual = owner["recovery_target"]
            death_y = (
                -peer.snapshot()["origin_offset"]
                if powers
                else int(Decimal(high) - Decimal(owner["origin_y"]))
            )
            wanted = [math.floor(peer.x), death_y, 0]
            check(actual == wanted, f"Expected owner marker {wanted}, received {actual}")
            check(
                host.call("status")["player"]["recovery_target"] is None,
                "Observer received private marker",
            )
            report.record("private-recovery", target=actual, observer=None)
            jump(host, low)
            reached(pair, (low, high), "opposite-swapped")
            for game, mark in zip(pair, reversed(marks)):
                probe(game, mark)
            report.data["stages"][report.args.scenario] = "passed"


def exercise(report):
    chosen = report.args.scenario
    if chosen in ("wide-anchors", "power-anchors"):
        return wide_anchors(report)
    if chosen == "far-terrain":
        return far_terrain(report)
    if chosen == "visibility":
        return visibility(report)
    if chosen == "vertical-visibility":
        return vertical_visibility(report)
    if chosen == "stability":
        return stability(report)
    if chosen == "redirects":
        return redirects(report)
    if chosen == "gravity":
        return gravity(report)
    if chosen == "tower":
        return tower(report)
    if chosen == "spectators":
        return spectators(report)
    if chosen == "sleep":
        return sleep_across_windows(report)
    if chosen == "skybox":
        return skybox(report)
    if chosen == "lighting":
        return lighting(report)
    if chosen.startswith("portal-"):
        import maxless_portal_cases

        return maxless_portal_cases.exercise(report, connected, wait_for, check)
    if chosen == "portals":
        return portal_travel(report)
    with connected(report, "first") as pair:
        report.data["stages"]["login"] = "passed"
        if not report.stage("shared-edit", pair, lambda: prepare(pair)):
            report.blocked("restart", "no verified shared marker")
            return
        near_block = "diamond_block"
        if chosen != "split":
            if report.stage("joint-flight", pair, lambda: overlap(pair)):
                near_block = "gold_block"
            else:
                near_block = None
        split = False
        if chosen != "nearby":
            arrived = report.stage(
                "separate-arrival", pair, lambda: travel(pair, FAR, "opposite-altitudes")
            )
            if arrived:
                report.stage("isolated-tracking", pair, lambda: tracking(pair, False))
                split = report.stage("separate-edits", pair, lambda: separate(pair))
            else:
                report.blocked("isolated-tracking", "players did not reach both altitudes")
                report.blocked("separate-edits", "players did not reach both altitudes")
            if split:
                report.stage("reunion", pair, lambda: reunite(pair))
            else:
                for stage in ("reunion", "restart-split"):
                    report.blocked(stage, "independent markers were not demonstrated")
        targets = FAR if split else NEAR
        # A missing split implementation is still a failure. Independently
        # exercise recovery of the shared marker when that path is available.
        travel(pair, targets, "before-save")
        if not split and near_block is None:
            # The first crossing might have succeeded before descent failed.
            # Never repair or create a marker to turn that failure into a pass.
            actual = pair[0].probe(210)
            near_block = (
                "gold_block" if actual["block"] == "minecraft:gold_block" else "diamond_block"
            )
        blocks = DISTANT_BLOCKS if split else [(210, near_block)] * 2
        markers(pair, blocks)
        pair[0].call("save", timeout=120)
        report.record("saved", targets=targets)
    with connected(report, "restart") as pair:
        stage = "restart-split" if split else "restart-nearby"
        recovered = report.stage(stage, pair, lambda: restored(pair, targets, blocks))
        if recovered and split and report.args.command_travel:
            report.stage("command-travel", pair, lambda: command_travel(pair))


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    for name in ("bins", "resources", "out"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument(
        "--scenario",
        choices=(
            "all",
            "nearby",
            "split",
            "portals",
            "portal-stack",
            "portal-boat",
            "portal-empty",
            "skybox",
            "lighting",
            "sleep",
            "spectators",
            "tower",
            "gravity",
            "stability",
            "redirects",
            "far-terrain",
            "wide-anchors",
            "power-anchors",
            "visibility",
            "vertical-visibility",
        ),
        default="all",
        help="nearby checks joint flight, split checks distant edits and reunion. "
        "Portals pins one player at spawn during a second player's Nether and End trips. "
        "Portal-stack checks stacked exits and two riders. Portal-boat retires the last rider's source. "
        "Portal-empty builds a new gate near a low local height. "
        "Lighting tests a roof in a separate vertical frame. Tower runs four headless players. "
        "Stability checks a shared inventory at a placement tie. Redirects checks execute targets "
        "and independent barrel inventories across a restart. "
        "Far-terrain checks mainland, void, cave and slot reuse across two heights. "
        "Power-anchors tests opposite one MiB signed positions with two clients and a restart. "
        "Visibility records solo flights across a saved platform at distance 8 or 12. "
        "Vertical-visibility checks a guest edit to a distant deck and restart. "
        "Skybox checks daylight under a configured roof. All three require Pillow.",
    )
    parser.add_argument("--seed", type=int, default=671233)
    parser.add_argument("--distance", type=int, default=3)
    parser.add_argument("--window-height", type=int, choices=(384, 640), default=640)
    parser.add_argument("--timeout", type=int, default=60, help="seconds per observation")
    parser.add_argument("--startup-timeout", type=int, default=480)
    parser.add_argument("--no-screenshots", action="store_true")
    parser.add_argument(
        "--command-travel",
        action="store_true",
        help="also check player-name and multi-player teleports after restart",
    )
    args = parser.parse_args()
    getcontext().prec = 128
    if args.scenario == "visibility" and args.distance < 8:
        parser.error("visibility needs --distance 8 or higher")
    if args.scenario in ("vertical-visibility", "skybox") and args.no_screenshots:
        parser.error(f"{args.scenario} needs screenshots")
    if min(args.timeout, args.startup_timeout) < 1 or args.distance < 2:
        parser.error("timeouts must be positive and render distance must be at least two")
    args.out = args.out.resolve()
    args.resources = args.resources.resolve()
    suffix = ".exe" if os.name == "nt" else ""
    args.client = args.bins.resolve() / ("horizon-client" + suffix)
    args.ctl = args.bins.resolve() / ("horizon-ctl" + suffix)
    for path in (args.client, args.ctl, args.resources / "horizon-resources.json"):
        if not path.is_file():
            parser.error(f"missing {path}")
    if args.out.exists():
        parser.error("--out must be a new directory")
    args.out.mkdir(parents=True)
    report = Report(args)
    report.record("start", scenario=args.scenario)
    try:
        exercise(report)
    except (
        Failure,
        OSError,
        ValueError,
        KeyError,
        subprocess.SubprocessError,
        KeyboardInterrupt,
    ) as err:
        report.data["stages"]["session"] = "failed"
        report.record("session", result="failed", error=f"{type(err).__name__}: {err}")
    success = all(value == "passed" for value in report.data["stages"].values())
    report.data["result"] = "passed" if success else "failed"
    report.record("complete", result=report.data["result"], stages=report.data["stages"])
    return 0 if success else 1


if __name__ == "__main__":
    sys.exit(main())
