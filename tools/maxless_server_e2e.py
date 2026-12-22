#!/usr/bin/env python3
"""Check a Maxless dedicated server and a native guest across a clean restart.

Run from a checkout with prepared resources and prebuilt binaries.

  python tools/maxless_server_e2e.py --bins target/fast --resources PATH --out NEW_DIR --agree-eula

--agree-eula records the operator's agreement to https://aka.ms/MinecraftEULA
only inside the disposable test server directory. All processes use loopback,
offline test identities, private control endpoints and isolated homes. Only the
report and optional F3 captures survive the test.
"""

import argparse
import copy
import hashlib
import json
import os
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import uuid
from contextlib import closing, contextmanager
from decimal import Decimal
from pathlib import Path

from maxless_lan_e2e import (
    FAR,
    HEIGHT,
    MARKER,
    NAMES,
    TOWER,
    Client,
    Failure,
    Report,
    check,
    far_frame,
    game_env,
    launch,
    markers,
    positions,
    ready,
    wait_for,
)

LOOPBACK = "127.0.0.1"
LEVEL = "MaxlessQA"
PEER = NAMES[1]
ANCHOR = 2
TARGET = FAR[0]
BLOCK = "emerald_block"


class ServerReport(Report):
    def __init__(self, args):
        super().__init__(args)
        self.data["players"] = [PEER, TOWER[ANCHOR]] if args.protected_spawn else [PEER]
        self.data["level_type"] = "maxless:terrain"

    def record(self, name, **values):
        # Raw runtime logs and chat stay in the disposable test root.
        values.pop("log", None)
        if isinstance(values.get("diagnostics"), dict):
            values["diagnostics"].pop("chat", None)
        super().record(name, **values)


def configure(game, args):
    check(args.agree_eula is True, "The dedicated test requires --agree-eula")
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind((LOOPBACK, 0))
        port = sock.getsockname()[1]
    # No caller-supplied overrides for the listener or the management services.
    settings = {
        "server-ip": LOOPBACK,
        "server-port": port,
        "online-mode": "false",
        "enforce-secure-profile": "false",
        "enable-query": "false",
        "enable-rcon": "false",
        "management-server-enabled": "false",
        "log-ips": "false",
        "max-players": 2 if args.protected_spawn else 1,
        "white-list": "true",
        "spawn-protection": 16 if args.protected_spawn else 0,
        "allow-flight": "true",
        "force-gamemode": "false",
        "gamemode": "creative",
        "pause-when-empty-seconds": -1,
        "view-distance": args.distance,
        "simulation-distance": args.distance,
        "sync-chunk-writes": "true",
        "level-name": LEVEL,
        "level-seed": args.seed,
        "level-type": "maxless:terrain",
        "generator-settings": '{"spacing":512,"floor":null,"ceiling":null}',
        "generate-structures": "false",
    }
    if args.far_terrain:
        settings["horizon-lod-distance"] = 16
        settings["generator-settings"] = '{"spacing":4096}'
    properties = game / "server.properties"
    text = "".join(f"{key}={value}\n" for key, value in settings.items())
    properties.write_text(text, encoding="ascii")
    check(properties.read_text(encoding="ascii") == text, "Incomplete server.properties")
    # The offline UUID is exactly the one computed by horizon_protocol::crypto.
    # Keep the dedicated whitelist on and admit only the synthetic players.
    entries = []
    for name in [PEER, TOWER[ANCHOR]] if args.protected_spawn else [PEER]:
        digest = hashlib.md5(f"OfflinePlayer:{name}".encode(), usedforsecurity=False).digest()
        entries.append({"name": name, "uuid": str(uuid.UUID(bytes=digest, version=3))})
    (game / "whitelist.json").write_text(json.dumps(entries), encoding="ascii")
    (game / "eula.txt").write_text("eula=true\n", encoding="ascii")
    return port


class Dedicated(Client):
    """Use the same authenticated ctl transport as a client, with server commands."""

    def __init__(self, report, run):
        self.report, self.args = report, report.args
        self.label = f"{run}-server"
        self.game = self.args.out / "server"
        self.game.mkdir(exist_ok=True)
        self.env = game_env(self.args.out / self.label)
        self.endpoint = self.args.out / f"{self.label}.json"
        self.log = self.args.out / f"{self.label}.log"
        self.last = None

    def status(self):
        status = self.call("server-status", timeout=10)
        players = status.get("players")
        check(isinstance(players, list), "Dedicated server did not report a roster")
        check(
            all(player.get("address") == LOOPBACK for player in players),
            "A dedicated connection did not use loopback",
        )
        self.last = {
            "online": len(players),
            "peer": any(player.get("name") == PEER for player in players),
            "chunks": status.get("chunks"),
        }
        return self.last

    def ready(self):
        check(self.process.poll() is None, f"{self.label} exited during startup")
        if not self.endpoint.is_file():
            return False
        try:
            return self.status()["online"] == 0
        except Failure:
            # StartupControl exposes the endpoint before the world is ready.
            return False

    def console(self, command, timeout=45):
        self.report.record("console", server=self.label, command=command)
        lines = self.call("console", command, timeout=timeout).get("output")
        check(isinstance(lines, list), "Dedicated console returned an invalid response")
        return lines

    def diagnostics(self):
        # Report known milestones and errors, never raw logs, status or endpoints.
        try:
            with self.log.open("rb") as log:
                log.seek(max(0, self.log.stat().st_size - 65536))
                tail = log.read()
        except OSError:
            tail = b""
        hints = {
            "bind-failed": b"FAILED TO BIND TO PORT",
            "eula-required": b"agree to the EULA",
            "world-loading": b"Preparing level",
            "ready": b"For help, type",
            "rebase": b"Maxless: frame origin",
            "stopping": b"Stopping server",
        }
        return {
            "exit": self.process.poll(),
            "last": self.last,
            "log_events": [name for name, text in hints.items() if text in tail],
        }

    def close(self):
        clean = False
        try:
            if self.process.poll() is None and self.endpoint.is_file():
                self.console("stop", timeout=30)
                clean = self.process.wait(timeout=120) == 0
        except (Failure, OSError, subprocess.TimeoutExpired):
            pass
        finally:
            if self.process.poll() is None:
                self.process.terminate()
                try:
                    self.process.wait(timeout=15)
                except subprocess.TimeoutExpired:
                    self.process.kill()
                    self.process.wait(timeout=15)
        self.report.record(
            "server-shutdown", server=self.label, clean=clean, diagnostics=self.diagnostics()
        )
        check(clean, f"{self.label} did not stop cleanly")


@contextmanager
def server(report, run):
    host = Dedicated(report, run)
    host.port = configure(host.game, report.args)
    # All engine flags precede --dedicated. No --maxless flag: the only
    # generator selection being exercised is server.properties.
    cmd = [
        host.args.server,
        "--resources",
        host.args.resources,
        "--game-dir",
        host.game,
        "--control-socket",
        host.endpoint,
        "--dedicated",
        "--nogui",
    ]
    check(host.env["HORIZON_TEST_LOOPBACK"] == "1", "Missing loopback protection")
    with host.log.open("wb") as log:
        host.process = subprocess.Popen(
            cmd,
            cwd=host.game,
            env=host.env,
            stdin=subprocess.DEVNULL,
            stdout=log,
            stderr=subprocess.STDOUT,
        )
    try:
        report.record("server-launch", server=host.label, pid=host.process.pid, port=host.port)
        wait_for(host.label + " readiness", host.ready, bool, host.args.startup_timeout)
        report.record("server-ready", server=host.label, status=host.last)
        yield host
    finally:
        failing = sys.exc_info()[0] is not None
        try:
            host.close()
        except Failure:
            if not failing:
                raise


def check_permissions(peer):
    # The ctl command returns when queued. Wait for the remote server's actual
    # unknown-command reply to the non-operator before judging the position.
    def denials():
        return sum(
            "Unknown or incomplete command" in line or "command.unknown.command" in line
            for line in peer.call("chat-log", 10).get("chat", [])
            if isinstance(line, str)
        )

    before = wait_for("initial frame", peer.snapshot, ready, peer.args.timeout)
    check(not denials(), "Unexpected command denial before the peer's request")
    peer.teleport(FAR[1])
    wait_for("non-operator teleport denial", denials, bool, peer.args.timeout)
    for count, line in enumerate(
        [
            "tp @s 0.5 #2^8388606 0.5",
            "execute in minecraft:overworld run tp @s 0.5 #-2^8388606 0.5",
        ],
        start=2,
    ):
        peer.call("command", line)
        wait_for(
            "non-operator power denial",
            denials,
            lambda n, expected=count: n >= expected,
            peer.args.timeout,
        )
    peer.call("wait", 4)
    after = peer.snapshot()
    origin = before["origin_y"]
    check(
        after["origin_y"] == origin and -64 <= Decimal(after["global_y"]) - Decimal(origin) < 320,
        "An unprivileged teleport moved the guest outside its original frame",
    )
    peer.report.record(
        "non-operator-teleport-denied",
        denied_commands=denials(),
        origin_y=origin,
        before_y=before["global_y"],
        after_y=after["global_y"],
    )


def protected_builds(host, peer):
    """An operator holds the original frame open. Try the same edit in three frames."""
    report = peer.report
    with launch(report, "anchor", port=host.port, peer_index=ANCHOR) as anchor:
        wait_for("anchor login", host.status, lambda s: s["online"] == 2, peer.args.timeout)
        host.console(f"op {anchor.name}")
        host.console(f"gamemode spectator {anchor.name}")
        host.console(f"tp {anchor.name} {anchor.x} 124 0.5")
        context = f"execute as {peer.name} at @s run"
        for height in (128, HEIGHT + 128, -HEIGHT + 128):
            host.console(f"gamemode spectator {peer.name}")
            host.console(f"tp {peer.name} {peer.x} {height} 0.5 0 90")
            main, row = positions((anchor, peer), "spawn-frames", ("124", str(height)))
            if height != 128:
                check(main["origin_y"] != row["origin_y"], "Expected two simulation frames")
            host.console(f"{context} fill ~ ~ ~ ~ ~2 ~ air")
            host.console(f"{context} setblock ~ ~-2 ~ stone")
            host.console(f"{context} setblock ~ ~-1 ~ gold_block")
            host.console(f"gamemode creative {peer.name}")
            wait_for(
                "creative builder",
                lambda: peer.call("state").get("gamemode"),
                lambda mode: mode == "creative",
                peer.args.timeout,
            )
            local = height - int(row["origin_y"]) - 1

            def target(local=local):
                return peer.call("block", int(peer.x), local, 0).get("block")

            wait_for("test block", target, lambda b: b == "minecraft:gold_block", peer.args.timeout)
            peer.call("look", 0, 90)
            for protected in (True, False):
                # Move the same square away for the positive control. The player,
                # held item and camera stay fixed between the two mouse clicks.
                host.console(f"setworldspawn {3 if protected else 64} 124 0")
                peer.call("wait", 14)
                peer.call("mouse", "left", "click")
                peer.call("wait", 17)
                actual = target()
                report.record("spawn-block", height=str(height), protected=protected, block=actual)
                expected = "minecraft:gold_block" if protected else "minecraft:air"
                check(
                    actual == expected,
                    f"Expected {expected} at {height} with protection {protected}",
                )
                if protected:
                    overlay = peer.call("messages", 1).get("actionbar") or ""
                    expected_pos = f"{int(peer.x)}, {height - 1}, 0"
                    report.record("protection-message", height=str(height), actionbar=overlay)
                    check(expected_pos in overlay, f"Missing {expected_pos} in {overlay!r}")
        host.console(f"deop {anchor.name}")
        host.console("setworldspawn 3 124 0")
        host.console(f"gamemode spectator {peer.name}")
        host.console(f"tp {peer.name} {peer.x} 124 0.5")
        positions((anchor, peer), "spawn-return", ("124", "124"))
    wait_for("anchor logout", host.status, lambda s: s["online"] == 1, peer.args.timeout)


def extreme_trip(host, peer, digits):
    """Drive the privileged console beyond both binary64 and native packet precision."""
    # Carry into an extra digit through movement and a relative command.
    # The absolute command parser's size budget must never become a wall.
    height = 10**digits - 1
    for index, (y, block) in enumerate(
        ((height, "lapis_block"), (-height, "diamond_block"), (height, "lapis_block"))
    ):
        target = f"{y}.125"
        host.console(f"tp {peer.name} {peer.x} {target} 0.5")
        row = positions((peer,), f"extreme-{index}", (target,))[0]
        check(Decimal(row["global_y"]) == Decimal(target), "Very large Y lost precision")
        if index < 2:
            host.console(f"setblock {MARKER[0]} {y} {MARKER[1]} minecraft:{block}")
        markers((peer,), [(y, block)])
        if index == 0:
            peer.capture("extreme")
        if index < 2:
            peer.move("space" if index == 0 else "shift")
            moved = peer.snapshot()
            carried = Decimal(moved["global_y"]).copy_abs() >= Decimal(height + 1)
            check(carried, "Flight stopped at the absolute command's digit limit")
            host.report.record("decimal-carry", position=moved)
    context = f"execute as {peer.name} at @s run"
    host.console(f"{context} tp @s ~ ~129 ~")
    beyond = height + 129
    positions((peer,), "beyond-absolute-input", (f"{beyond}.125",))
    host.console(f"{context} setblock ~-2 ~ ~ gold_block")
    markers((peer,), [(beyond, "gold_block")])
    host.report.record("extreme-positions", digits=digits, signs=["+", "-"], marker_recovered=True)


def crossing(host, peer):
    """Exercise a real motion-driven rebase on either version of the wire."""
    peer.call("lod-distance", 16)
    host.console(f"tp {peer.name} {peer.x} 217.5 0.5 -24 23")
    positions((peer,), "crossing-position", ("217.5",))
    far_frame(peer, "server", True, "before")
    before = peer.call("status")
    origin = int(before["player"]["origin_y"])
    peer.call("key", "space", "down")
    try:
        for _ in range(60):
            peer.call("wait", 2)
            after = peer.call("status")
            if int(after["player"]["origin_y"]) != origin:
                break
    finally:
        peer.call("key", "space", "up")
    check(int(after["player"]["origin_y"]) == origin + 128, "Expected a one-step climb")
    host.report.record("crossing", origin=origin + 128, lod=after["lod"])
    far_frame(peer, "server", True, "after")
    peer.call("lod-distance", 0)
    far_frame(peer, "none", False, "disabled")


def offered_terrain(host, peer):
    peer.call("lod-distance", 16)
    for label, y, solid in [
        ("server-mainland", "124", True),
        ("server-gap", f"{(1 << 207) + 2048}.125", False),
        ("server-rock", f"-{(1 << 207) - 128}.25", True),
        ("server-gap-return", f"{(1 << 207) + 2048}.125", False),
    ]:
        host.console(f"tp {peer.name} {peer.x} {y} 0.5")
        positions((peer,), label + "-position", (y,))
        far_frame(peer, "server", solid, label)
    peer.call("lod-distance", 0)
    far_frame(peer, "none", False, "server-disabled")


def visit(report, run):
    timeout = report.args.timeout
    with server(report, run) as host:
        with launch(report, run, port=host.port) as peer:
            try:
                wait_for(
                    "dedicated login",
                    host.status,
                    lambda s: s["online"] == 1 and s["peer"],
                    timeout,
                )
                if run == "first":
                    if report.args.crossing_only:
                        wait_for("initial frame", peer.snapshot, ready, timeout)
                    else:
                        check_permissions(peer)
                    if report.args.protected_spawn:
                        protected_builds(host, peer)
                    host.console(f"gamemode spectator {peer.name}")
                    wait_for(
                        "spectator",
                        lambda: peer.call("state").get("gamemode"),
                        lambda mode: mode == "spectator",
                        timeout,
                    )
                    if report.args.crossing_only:
                        crossing(host, peer)
                        return
                    if report.args.far_terrain:
                        offered_terrain(host, peer)
                    host.console(f"tp {peer.name} {peer.x} {TARGET} 0.5")
                elif report.args.address_digits:
                    # Check the larger position and edit before the console is
                    # allowed to move the player back to the ordinary marker.
                    beyond = 10**report.args.address_digits + 128
                    positions((peer,), "beyond-input-recovered", (f"{beyond}.125",))
                    markers((peer,), [(beyond, "gold_block")])
                    host.console(f"tp {peer.name} {peer.x} {TARGET} 0.5")

                row = positions((peer,), run + "-position", (TARGET,))[0]
                check(Decimal(row["global_y"]) == Decimal(TARGET), "Teleport lost its fractional Y")
                if run == "first":
                    before = peer.probe(HEIGHT)
                    check(
                        before["loaded"]
                        and before["stable"]
                        and before["block"] != "minecraft:" + BLOCK,
                        "Marker site not fresh",
                    )
                    report.record("before-edit", read=before)
                    host.console(f"setblock {MARKER[0]} {HEIGHT} {MARKER[1]} minecraft:{BLOCK}")
                markers((peer,), [(HEIGHT, BLOCK)])
                peer.capture("marker")
                if run == "first":
                    if report.args.address_digits:
                        extreme_trip(host, peer, report.args.address_digits)
                    lines = host.console("save-all flush", timeout=120)
                    check(any("Saved the game" in line for line in lines), "Save was not confirmed")
                    report.record("save-confirmed")
            except Failure:
                report.record("failed-observation", client=peer.last, server=host.diagnostics())
                raise
        wait_for("dedicated logout", host.status, lambda s: s["online"] == 0, timeout)
    # Inspect the files only after the engine has flushed SQLite and exited.
    world = host.game / LEVEL
    database = world / "maxless" / "terrain.sqlite3"
    check((world / "level.dat").is_file() and database.is_file(), "Incomplete Maxless save")
    check(database.stat().st_size > 0, "Empty Maxless database")
    # The temporary server directory is discarded. Check both closed
    # databases here while the independent SQLite reader can still see them.
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
        db.execute("PRAGMA trusted_schema=OFF")
        check(db.execute("PRAGMA integrity_check").fetchall() == [("ok",)], "Database damage")
        pages = db.execute("SELECT COUNT(*) FROM slabs WHERE kind = 'region'").fetchone()[0]
        check(pages > 0, "No terrain persisted after editing the marker")
    report.record(
        "closed-save",
        run=run,
        database_bytes=database.stat().st_size,
        integrity="ok",
        region_pages=pages,
    )


def run(args):
    check(args.agree_eula is True, "The dedicated test requires --agree-eula")
    args.out.mkdir(parents=True, exist_ok=False)
    report = ServerReport(args)
    report.record("start", seed=args.seed, distance=args.distance)
    phase = "first"
    try:
        # server.properties can acquire generated secrets on startup. Retain
        # neither that file nor the server, client, control or home directories.
        with tempfile.TemporaryDirectory(prefix="instance-", dir=args.out) as temporary:
            report.args = copy.copy(args)
            report.args.out = Path(temporary)
            for phase in (("first",) if args.crossing_only else ("first", "restart")):
                visit(report, phase)
                report.data["stages"][phase] = "passed"
                if not args.no_screenshots:
                    names = ["before", "after", "disabled"] if args.crossing_only else ["marker"]
                    if phase == "first" and args.far_terrain and not args.crossing_only:
                        names.extend(
                            (
                                "server-mainland",
                                "server-gap",
                                "server-rock",
                                "server-gap-return",
                                "server-disabled",
                            )
                        )
                    if phase == "first" and args.address_digits:
                        names.append("extreme")
                    for name in names:
                        image = report.args.out / f"{phase}-{PEER}-{name}.png"
                        shutil.copyfile(image, args.out / image.name)
                report.record(phase, result="passed")
            phase = "cleanup"
    except (
        Failure,
        OSError,
        ValueError,
        KeyError,
        subprocess.SubprocessError,
        sqlite3.Error,
        KeyboardInterrupt,
    ) as err:
        report.data["stages"][phase] = "failed"
        report.data["result"] = "failed"
        # Native errors can contain profile paths. Only harness-generated errors
        # name the observation that failed.
        reason = str(err).split(", see ", 1)[0] if isinstance(err, Failure) else type(err).__name__
        report.record("complete", result="failed", phase=phase, error=reason)
        return 1
    report.data["result"] = "passed"
    report.record("complete", result="passed")
    return 0


def main():
    parser = argparse.ArgumentParser(
        description=__doc__,
        allow_abbrev=False,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument(
        "--agree-eula",
        action="store_true",
        required=True,
        help="record your Minecraft EULA agreement for this disposable server",
    )
    for flag in ("bins", "resources", "out"):
        parser.add_argument("--" + flag, type=Path, required=True)
    parser.add_argument("--server-bins", type=Path, help="use a second build for the server")
    parser.add_argument("--crossing-only", action="store_true",
                        help="test just the 128-block far terrain crossing on loopback")
    parser.add_argument("--seed", type=int, default=671233)
    parser.add_argument("--distance", type=int, choices=range(2, 33), metavar="2..32", default=3)
    parser.add_argument("--startup-timeout", type=int, default=480)
    parser.add_argument("--timeout", type=int, default=60)
    parser.add_argument("--no-screenshots", action="store_true")
    parser.add_argument(
        "--far-terrain",
        action="store_true",
        help="also test negotiated 16-chunk far terrain at widely separated heights",
    )
    parser.add_argument(
        "--protected-spawn",
        action="store_true",
        help="check protected and ordinary building with a second player holding spawn open",
    )
    parser.add_argument(
        "--address-digits",
        type=int,
        default=0,
        help="also exercise exact signed positions with 20 to 4096 digits on the server console",
    )
    args = parser.parse_args()
    if args.crossing_only:
        if args.address_digits or args.protected_spawn:
            parser.error("--crossing-only does not run other test scenarios")
        args.far_terrain = True
    if args.address_digits != 0 and not 20 <= args.address_digits <= 4096:
        parser.error("address digits must be 20 through 4096")
    if min(args.startup_timeout, args.timeout) < 1:
        parser.error("timeouts must be positive")
    args.out = args.out.resolve()
    if args.out.exists():
        parser.error("--out must be a new directory")
    args.resources = args.resources.resolve()
    suffix = ".exe" if os.name == "nt" else ""
    args.client = args.bins.resolve() / ("horizon-client" + suffix)
    args.ctl = args.bins.resolve() / ("horizon-ctl" + suffix)
    args.server = (args.server_bins or args.bins).resolve() / ("horizon-client" + suffix)
    for path in (args.client, args.server, args.ctl, args.resources / "horizon-resources.json"):
        if not path.is_file():
            parser.error(f"missing {path}")
    args.scenario = "dedicated"
    return run(args)


if __name__ == "__main__":
    sys.exit(main())
