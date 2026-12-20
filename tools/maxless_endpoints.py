"""Largest signed origin snapshots for the isolated Maxless client harness."""

import gzip
import hashlib
import math
import random
import sqlite3
import struct
import time
import zlib


def endpoints(launch, settle, capture, record, game, *, irregular=False):
    """Seed closed test anchors at the two physical edges or two full-width imports."""
    width = 1 << 20

    def cmd(t, ticks=10):
        call("command", t)
        call("wait", ticks)

    with launch("setup", "--maxless") as (call, _, _):
        cmd("gamemode spectator")
        cmd("tp @s 0.5 100 0.5")
        assert settle(call)["player"]["origin_y"] == "0"
        call("save")
    # This process alone created the profile. The game is closed now.
    world = game / "saves" / "Test"
    (player,) = (world / "players" / "data").glob("*.dat")
    initial = gzip.decompress(player.read_bytes())
    src = b"\x08\x00\rMaxlessOrigin\x00\x010"
    where = b"\x09\x00\x03Pos\x06\x00\x00\x00\x03"
    assert initial.count(src) == initial.count(where) == 1
    at = initial.index(where) + len(where)
    assert struct.unpack_from(">ddd", initial, at) == (0.5, 100.0, 0.5)
    limit = 1 << (8 * width - 1)
    if irregular:
        # Full-width in both signs, with no power shortcut or packable first
        # digit. Stay halfway inside each 65,536-block prefix while visiting.
        middle = random.Random(671233).randbytes(width - 3)
        limit = int.from_bytes(b"\x35" + middle + b"\x80\x00", "big")

    def encoded(n):
        return (
            b"\x07\x00\rMaxlessOrigin"
            + struct.pack(">I", width)
            + n.to_bytes(width, "big", signed=True)
        )

    def block_for(n):
        raw = n.to_bytes(width, "big", signed=True)
        return (
            "#" + hashlib.sha256(raw[:-2]).hexdigest() + ":" + str(int.from_bytes(raw[-2:], "big"))
        )

    def pose(stage):
        s = settle(call, timeout=155)
        p = s["player"]
        o = int(p["origin_hex"], 16)
        y = p["position"][1]
        assert p["origin_y"] == block_for(o)
        assert p["global_y"].split(".")[0] == block_for(o + math.floor(y)), p["global_y"]
        assert p["origin_y"].startswith("#") and len(p["global_y"]) <= 84
        assert abs(abs(o) - limit) < 10000, "unexpected frame after transfer"
        record(
            stage,
            direction="down" if o < 0 else "up",
            bits=o.bit_length(),
            signed_bytes=width,
            offset=o - (limit if o > 0 else -limit),
            local=y,
            global_token=p["global_y"],
            chunks=s.get("chunks"),
            ticks=s["ticks"],
        )
        return o, y

    def chord(first, second):
        call("key", first, "down")
        try:
            call("key", second, "tap")
        finally:
            call("key", first, "up")

    returns = []
    for label, sign, y, button, marker in [
        ("up", 1, 221.125, "space", "emerald_block"),
        ("down", -1, 34.5, "shift", "gold_block"),
    ]:
        edge = sign * limit
        end = edge if irregular else edge + (-448 if sign > 0 else 192)
        anchor = end - sign * 128
        raw = bytearray(initial)
        struct.pack_into(">d", raw, at + 8, y)
        player.write_bytes(gzip.compress(raw.replace(src, encoded(anchor))))
        with launch(label) as (call, _proc, _):
            assert pose("arrived") == (anchor, y)
            cmd("setblock ~2 ~-1 ~ " + marker)
            assert call("block", 2, math.floor(y) - 1, 0)["block"] == "minecraft:" + marker
            began = time.perf_counter()
            call("key", button, "down")
            try:
                call("wait", 27)
            finally:
                call("key", button, "up")
            call("wait", 44)
            o, py = pose("shifted")
            assert o == end
            record(
                "cost",
                seconds=time.perf_counter() - began,
                usage="71 ticks, controls and stabilization",
            )
            target = math.floor(y) - 1 - sign * 128
            assert call("block", 2, target, 0)["block"] == "minecraft:" + marker
            if irregular:
                local = 178.5 if sign > 0 else 60.5
            else:
                cmd("tp @s ~ ~" + str(1024 * sign) + " ~", 23)
                assert pose("outward_refused") == (o, py)
                # The last frame may be used right up to its legal end.
                local = 446.5 if sign > 0 else -191.5
            cmd("tp @s ~ ~" + str(round(local - py, 11)) + " ~", 30)
            last, local_y = pose("boundary")
            assert last == end and abs(local_y - local) < 0.00001
            py = local_y
            assert call("status")["debug"]["private_clipboard"]
            chord("f3", "c")
            call("wait", 5)
            text = call("status")["debug"]["clipboard"]
            assert (
                len(text) < 256
                and " #" in text
                and text.split()[7].split(".")[0] == block_for(o + math.floor(py))
            )
            returns.append((o, py, text, target, marker))
            call("key", "f3", "tap")
            call("wait", 7)
            capture(call, label + "-edge")
            call("save")
        assert gzip.decompress(player.read_bytes()).count(encoded(end)) == 1
        with launch(label + "-restart") as (call, _, _):
            assert pose("reopen") == (o, py)
            assert call("block", 2, target, 0)["block"] == "minecraft:" + marker
            cmd("tp @s ~ ~" + str(-896 * sign) + " ~", 26)
            inward, iy = pose("inward")
            assert inward != o and abs((inward - o) + iy - py + sign * 896) < 0.00001
            for expect, sy, text, local, kind in returns:
                cmd(text[1:], 30)
                again, ry = pose("return")
                assert (again - expect) + math.floor(ry) == math.floor(sy)
                assert call("block", 2, local + expect - again, 0)["block"] == "minecraft:" + kind
            call("save")

    def travel_to_site(site):
        expect, _, text, _, _ = site
        cmd("gamemode spectator", 6)
        cmd(text[1:], 32)
        old, dy = pose("visit")
        offset = (expect - old) + 128.5 - dy
        cmd("tp @s ~ ~" + str(round(offset, 9)) + " ~", 20)
        cmd("fill ~-2 ~ ~-2 ~2 ~6 ~2 air")
        cmd("fill ~-2 ~-1 ~-2 ~2 ~-1 ~2 smooth_stone")
        cmd("gamemode survival", 24)
        origin, y = pose("stand")
        p = call("status")["player"]
        assert p["on_ground"] and abs((origin - expect) + y - 128) < 1e-7
        return p["global_y"]

    # Opposite endpoints make the private death marker independent of the
    # first frame. Both signed snapshots must reach the real recipient.
    with launch("two-anchors") as (call, _, _):
        spawn = travel_to_site(returns[0])
        cmd("spawnpoint @s ~ ~ ~")
        dead = travel_to_site(returns[1])
        cmd("kill @s", 30)
        assert call("status")["screen"] == "dead"
        call("click", "respawn")
        call("wait", 52)
        pose("respawn")
        p = call("status")["player"]
        assert p["health"] > 0 and p["global_y"] == spawn and p["recovery_target"] is None
        call("save")
    saved = gzip.decompress(player.read_bytes())
    record(
        "snapshot",
        raw_bytes=len(saved),
        disk_bytes=player.stat().st_size,
        player_tags=saved.count(b"MaxlessOrigin"),
        death_tags=saved.count(b"MaxlessDeathOrigin"),
    )
    assert b"MaxlessDeathOrigin" in saved
    with launch("compass") as (call, _, _):
        pose("rejoin")
        p = call("status")["player"]
        assert p["global_y"] == spawn and p["recovery_target"] is None
        assert travel_to_site(returns[1]) == dead
        p = call("status")["player"]
        target = [0, int(p["position"][1]), 0]
        assert p["recovery_target"] == target
        record("compass-restored", target=target, spawn=spawn, death=dead)
        call("save")
    path = world / "maxless/terrain.sqlite3"
    with sqlite3.connect(path.as_uri() + "?mode=ro&immutable=1", uri=True) as db:
        assert db.execute("pragma integrity_check").fetchall() == [("ok",)]
        assert db.execute("pragma user_version").fetchone() == (7 if irregular else 8,)
        data = db.execute("select id,prefix,crc,digest from prefixes").fetchall()
        expected = {}
        if irregular:
            for sign in [1, -1]:
                raw = (sign * limit).to_bytes(width, "big", signed=True)
                expected[raw[:-2]] = raw[:-2]
        else:
            # Include the two physical intervals outside the player range.
            # Derive the high bytes independently from exact signed arithmetic.
            for sign in [1, -1]:
                tag = (8 * width - 17) | (0x800000 if sign < 0 else 0)
                for delta in [-1, 0]:
                    q = (sign * limit >> 16) + delta
                    size = ((q if q >= 0 else ~q).bit_length() + 8) // 8
                    key = tag.to_bytes(3, "big") + (b"\xff" if delta else b"")
                    expected[key] = q.to_bytes(size, "big", signed=True)
        assert len(data) == len(expected) and {row[1] for row in data} == set(expected)
        for number, key, crc, digest in data:
            high = expected[key]
            assert zlib.crc32(high, zlib.crc32(number.to_bytes(8, "big"))) == crc
            assert hashlib.sha256(high).digest() == digest
        record(
            "verified",
            codes=sorted(
                hashlib.sha256(key).hexdigest() if irregular else key.hex() for key in expected
            ),
            stored=sum(map(len, expected)),
            expanded=sum(map(len, expected.values())),
            database=path.stat().st_size,
            ok=True,
        )
