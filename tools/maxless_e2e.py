#!/usr/bin/env python3
"""Exercise an actual game binary in an isolated home via Horizon's control interface."""

import argparse
import hashlib
import itertools
import json
import os
import shlex
import shutil
import sqlite3
import subprocess
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor, TimeoutError
from contextlib import contextmanager
from decimal import Decimal
from pathlib import Path

import maxless_endpoints
import maxless_interactions
import maxless_save_cases
from maxless_lan_e2e import game_env


def check_pillars(launch, settle, record, game):
    """Build on opposite sides of the world by holding jump and use in Survival."""
    sites = [(1 << 207, "gold_block"), (-(1 << 207), "iron_block")]

    def command(call, line, ticks=5):
        call("command", line)
        call("wait", ticks)

    def inspect(call, base, material, stage):
        player = settle(call)["player"]
        origin = int(player["origin_y"])
        column = [
            call("block", 0, base + offset - origin, 0)["block"] for offset in range(217, 236)
        ]
        record(
            stage + "-" + material,
            origin=str(origin),
            blocks=column,
            y=player["global_y"],
        )
        assert column[0] == "minecraft:smooth_stone"
        assert column[1:17] == ["minecraft:" + material] * 16, column
        assert column[17:] == ["minecraft:air"] * 2

    with launch("tower", "--maxless") as (call, _, _sample):
        command(call, "difficulty peaceful")
        command(call, "effect give @s minecraft:night_vision 600 0 true")
        for base, material in sites:
            command(call, "gamemode spectator")
            command(call, f"tp @s 0.5 {base + 100} 0.5 0 90", 24)
            assert int(settle(call)["player"]["origin_y"]) == base
            command(call, f"fill -2 {base + 218} -2 2 {base + 240} 2 air")
            command(call, f"fill -2 {base + 217} -2 2 {base + 217} 2 smooth_stone")
            command(call, f"tp @s 0.5 {base + 218} 0.5 0 90")
            command(call, "gamemode survival", 12)
            command(
                call,
                f"item replace entity @s weapon.mainhand with minecraft:{material} 16",
            )
            call("look", 0, 90)
            call("wait", 7)
            start = settle(call)
            assert start["player"]["on_ground"] and int(start["player"]["origin_y"]) == base
            assert start["held"] == {"item": "minecraft:" + material, "count": 16}
            trace = []
            call("key", "space", "down")
            try:
                call("mouse", "right", "down")
                try:
                    for _ in range(36):
                        call("wait", 9)
                        state = call("status")
                        player = state["player"]
                        held = state.get("held") or {}
                        trace.append(
                            [
                                player["global_y"],
                                player["origin_y"],
                                held.get("count", 0),
                            ]
                        )
                        if not held.get("count"):
                            break
                finally:
                    call("mouse", "right", "up")
            finally:
                call("key", "space", "up")
            call("wait", 28)
            after = settle(call)
            record(
                "build-" + material,
                ticks=after["ticks"] - start["ticks"],
                trace=trace,
                held=after.get("held"),
                landed=after["player"],
            )
            assert Decimal(after["player"]["global_y"]) == base + 234
            assert after["player"]["on_ground"] and int(after["player"]["origin_y"]) == base + 128
            assert not (after.get("held") or {}).get("count")
            inspect(call, base, material, "built")
            call("key", "f3", "tap")
            call("wait", 8)
            call("screenshot", game.parent / (material + "-pillar.png"))
            call("key", "f3", "tap")
            call("wait", 4)
        call("save")
    with launch("restart") as (call, _, _sample):
        assert not (settle(call).get("held") or {}).get("count")
        for base, material in reversed(sites):
            if base > 0:
                command(call, "gamemode spectator")
                command(call, f"tp @s 0.5 {base + 234} 0.5 0 90", 24)
            assert Decimal(settle(call)["player"]["global_y"]) == base + 234
            inspect(call, base, material, "reopened")


def check_drop_travel(launch, settle, record, capture):
    """Follow a real Survival drop more than 1,700 blocks through a clear sky interval."""
    base = 1 << 207
    high, landing = base + 2464, base + 704

    def command(text, ticks=6):
        call("command", text)
        call("wait", ticks)

    def read_drop(stage):
        command("data get entity @e[type=item,limit=1] Pos")
        line = call("chat-log", 1)["chat"][0]
        frame = int(call("status")["player"]["origin_y"])
        coords = line.rsplit("[", 1)[-1].rstrip("]").split(",")
        assert len(coords) == 3, (stage, line, frame)
        x, dy, z = [float(c.strip().removesuffix("d")) for c in coords]
        record(stage, x=x, local=dy, z=z, frame=str(frame), relative=frame - base + dy)
        return x, frame - base + dy, z

    def diamonds():
        return call("inventory")["counts"].get("minecraft:diamond", 0)

    with launch("ledge", "--maxless", "--maxless-spacing", "4096") as (call, _, _):
        command("gamemode spectator")
        command(f"tp @s 0.5 {landing + 35} 0.5 0 0", 25)
        settle(call)
        command(f"fill -5 {landing - 1} -3 5 {landing - 1} 28 emerald_block")
        command(f"tp @s 0.5 {high} 0.5 0 0", 25)
        frame = int(settle(call)["player"]["origin_y"])
        command(f"setblock 0 {high - 1} 0 gold_block")
        command("gamemode survival")
        command("item replace entity @s weapon.mainhand with diamond")
        assert diamonds() == 1
        call("key", "q", "tap")
        call("wait", 24)
        assert diamonds() == 0
        read_drop("thrown")
        call("wait", 238)
        _, offset, _ = read_drop("waiting")
        assert frame - base - 192 <= offset < frame - base - 191
        call("save")
    with launch("follow") as (call, _, _):
        first = settle(call)["player"]
        assert int(first["origin_y"]) == frame
        assert read_drop("after-restart")[1] == offset
        command("gamemode spectator")
        call("scroll-at", 100, 100, 36)
        command("time set noon")
        trace = []
        call("key", "shift", "down")
        try:
            deadline = time.monotonic() + 180
            while True:
                call("wait", 1)
                state = call("status")
                pos = state["player"]
                relative_y = float(Decimal(pos["global_y"]) - base)
                trace.append([relative_y, int(pos["origin_y"]) - base, state["chunks"]])
                if relative_y < 755:
                    break
                assert time.monotonic() < deadline
        finally:
            call("key", "shift", "up")
        call("wait", 170)
        settle(call)
        origins = [k for k, _ in itertools.groupby(r[1] for r in trace)]
        record("keyboard", origins=origins, samples=trace)
        assert len(origins) >= 13 and all(a - b == 128 for a, b in itertools.pairwise(origins))
        assert min(r[2] for r in trace) > 0
        x, y, z = read_drop("on-platform")
        assert abs(y - 704) < 0.001
        command(f"tp @s {x:.6f} {landing + 2} {z - 3:.6f} 0 30", 12)
        call("key", "f1", "tap")
        call("wait", 5)
        capture(call, "recovered")
        call("key", "f1", "tap")
        command(f"tp @s {x:.6f} {landing} {z:.6f} 0 0", 12)
        command("gamemode survival", 25)
        record("collected", diamonds=diamonds(), y=call("status")["player"]["global_y"])
        assert diamonds() == 1
        call("save")
    with launch("recovered") as (call, _, _):
        player = settle(call)["player"]
        assert int(Decimal(player["global_y"])) == landing
        assert diamonds() == 1
        record("preserved", diamonds=diamonds(), y=player["global_y"])


def check_vehicles(launch, settle, record, capture):
    """Drop two containers and launch a cart into the ceiling of the next slice."""
    tags = ("CargoCart", "Freight", "Rising")

    def command(text, ticks=5):
        call("command", text)
        call("wait", ticks)

    def sample(name, stage):
        target = f"@e[tag={name},limit=1]"
        command(f"data get entity {target} Pos", 4)
        line = call("chat-log", 1)["chat"][0]
        frame = int(call("status")["player"]["origin_y"])
        parts = line.rsplit("[", 1)[-1].rstrip("]").split(",")
        height = frame + float(parts[1].strip().removesuffix("d")) if len(parts) == 3 else None
        contents = None
        if name != "Rising":
            command(f"data get entity {target} Items[0].count")
            contents = call("chat-log", 1)["chat"][0]
        record(stage + "-" + name, text=line, frame=frame, y=height, contents=contents)
        assert height is not None, line
        if name == "Rising":
            if stage == "released":
                assert abs(height - 1338) < 0.01
            else:
                assert 1343 <= height < 1344
                command(f"data get entity {target} Motion[1]")
                speed = call("chat-log", 1)["chat"][0].split()[-1]
                assert float(speed.removesuffix("d")) > 0
        else:
            assert abs(height - 704) < 0.01
            count = 17 if name == "CargoCart" else 29
            assert contents.split()[-1] == str(count), contents
            command(f"data get entity {target} Items[0].id")
            assert "minecraft:diamond" in call("chat-log", 1)["chat"][0]

    def move(height):
        command(f"tp @s 0.5 {height} 0.5 0 30", 22)
        return int(settle(call)["player"]["origin_y"])

    def inspect(stage):
        for name in tags:
            sample(name, stage)

    with launch("cargo", "--maxless", "--maxless-spacing", "4096") as (call, _, _):
        command("gamemode spectator")
        assert move(740) == 640
        command("fill -6 703 -4 6 703 4 smooth_stone")
        assert move(1160) == 1024
        command("fill -8 1344 -3 8 1344 3 red_concrete")
        command("fill -8 1337 -3 8 1337 3 smooth_stone")
        assert move(1000) == 896
        for kind, name, x, count in [
            ("chest_minecart", "CargoCart", -3.5, 17),
            ("oak_chest_boat", "Freight", 3.5, 29),
        ]:
            command(
                f'summon {kind} {x} 717 0.5 {{Tags:["{name}"],Items:[{{Slot:0b,id:"minecraft:diamond",count:{count}}}]}}',
                1,
            )
        command('summon minecart 0.5 1342 0.5 {Tags:["Rising"],Motion:[0d,2.5d,0d]}', 1)
        call("wait", 145)
        inspect("edge")
        call("save")
    with launch("cargo-open") as (call, _, _):
        assert int(settle(call)["player"]["origin_y"]) == 896
        inspect("restart")
        assert move(1160) == 1024
        call("wait", 60)
        sample("Rising", "released")
        assert move(740) == 640
        call("wait", 60)
        sample("Freight", "landed")
        sample("CargoCart", "landed")
        command("tp @s 0.5 709 -6.5 0 33", 16)
        call("key", "f1", "tap")
        call("wait", 5)
        capture(call, "cargo")
        call("key", "f1", "tap")
        call("save")


def check_edges(launch, settle, record, capture):
    """Spot-check an edge feature, then drop objects across an unloaded boundary."""

    def command(text, ticks=5):
        call("command", text)
        call("wait", ticks)

    def locate(stage, landed=False):
        positions = {}
        frame = int(call("status")["player"]["origin_y"])
        for tag in ("Catch", "Stand", "Sand", "Orb", "Pig", "Arrow", "Spear"):
            command(f"data get entity @e[tag={tag},limit=1] Pos", 3)
            line = call("chat-log", 1)["chat"][0]
            if landed and tag == "Sand":
                # The falling entity has become a block.
                continue
            coords = line.rsplit("[", 1)[-1].rstrip("]").split(",")
            assert len(coords) == 3, (stage, tag, line)
            positions[tag] = float(coords[1].strip().removesuffix("d")) + frame
        record(stage, positions=positions, frame=frame)
        return positions

    with launch("edges", "--maxless", "--maxless-spacing", "4096") as (call, _, _):
        command("gamemode spectator")
        for destination, origin in [(-300, -384), (-128, -256), (76, 0), (-300, -384)]:
            command(f"tp @s 4364.5 {destination} -4062.5 0 83", 20)
            assert int(settle(call)["player"]["origin_y"]) == origin
            block = call("block", 4364, 63 - origin, -4063)
            record("ruin", frame=origin, block=block["block"])
            assert block["loaded"] and block["block"] == "minecraft:stone_bricks", block
        command("tp @s 0.5 740 0.5", 20)
        frame = int(settle(call)["player"]["origin_y"])
        command("fill -9 703 -3 3 703 3 emerald_block")
        # Pen a normally ticking pig above the platform. NoAI would also
        # suppress falling and invalidate this test.
        command("fill -8 704 -1 -6 710 1 glass")
        command("fill -7 704 0 -7 710 0 air")
        assert call("block", 0, 703 - frame, 0)["block"] == "minecraft:emerald_block"
        command("tp @s 0.5 1000 0.5", 20)
        assert settle(call)["player"]["origin_y"] == "896"
        for kind, pos, data in [
            (
                "item",
                "0.5 728 0.5",
                'Item:{id:"minecraft:diamond",count:13},Tags:["Catch"],PickupDelay:0s',
            ),
            ("armor_stand", "2.5 728 1.5", 'Tags:["Stand"]'),
            (
                "falling_block",
                "-1.5 728 0.5",
                'Time:1,BlockState:{id:"minecraft:sand"},Tags:["Sand"]',
            ),
            ("experience_orb", "1.5 728 -1.5", 'Value:3s,Tags:["Orb"]'),
            ("pig", "-6.5 706 0.5", 'Invulnerable:1b,PersistenceRequired:1b,Tags:["Pig"]'),
            ("arrow", "2.5 717 -2.5", 'Tags:["Arrow"]'),
            ("trident", "-3.5 719 2.5", 'Tags:["Spear"],pickup:1b'),
        ]:
            command(f"summon {kind} {pos} {{{data},Motion:[0d,0d,0d]}}", 1)
        released = locate("released")
        assert all(y >= 704 for y in released.values())
        call("wait", 145)
        edge = locate("edge")
        assert all(704 <= y < 705 for y in edge.values()), edge
        call("save")
    with launch("lower") as (call, _, _):
        assert settle(call)["player"]["origin_y"] == "896"
        restored = locate("restored")
        assert all(704 <= y < 705 for y in restored.values()), restored
        command("tp @s 0.5 740 0.5", 20)
        frame = int(settle(call)["player"]["origin_y"])
        call("wait", 56)
        landed = locate("landed", landed=True)
        assert all(abs(y - 704) < 0.1 for y in landed.values()), landed
        for tag in ("Arrow", "Spear"):
            command(f"data get entity @e[tag={tag},limit=1] inGround")
            assert call("chat-log", 1)["chat"][0].endswith("1b")
        assert call("block", -2, 704 - frame, 0)["block"] == "minecraft:sand"
        command("tp @s 0.5 704 0.5 -40 15", 8)
        command("gamemode survival", 20)
        count = call("inventory")["counts"].get("minecraft:diamond", 0)
        assert count == 13, count
        command("tp @s -3.5 704 2.5 -100 12", 25)
        spears = call("inventory")["counts"].get("minecraft:trident", 0)
        record("pickup", diamonds=count, tridents=spears)
        assert spears == 1, spears
        capture(call, "collection")
        call("save")
    with launch("after-collection") as (call, _, _):
        settle(call)
        assert call("inventory")["counts"].get("minecraft:diamond", 0) == 13
        assert call("inventory")["counts"].get("minecraft:trident", 0) == 1
        command("data get entity @e[tag=Catch,limit=1] Pos")
        assert "No entity" in call("chat-log", 1)["chat"][0]


def check_release(launch, settle, record, game):
    """Press and release use, equip armor and drop a stack during a stalled shift."""
    with launch("handoff", "--maxless") as (call, _, _sample):
        # Exposes the authoritative holding state through the loopback test
        # control API. The only connected client is the owner.
        call("lan", "open", 0, "commands")
        call("wait", 20)

        def server():
            (guest,) = call("lan", "status")["guests"]
            return guest

        path = game / "saves" / "Test" / "maxless" / "terrain.sqlite3"
        for base, action, item in [
            (0, "release", "shield"),
            (128, "raise", "shield"),
            (256, "armor", "diamond_helmet"),
            (384, "drop", "diamond 23"),
        ]:
            y = base + 223
            for cmd in [
                "gamemode spectator",
                f"tp @s 0.5 {y} 0.5 0 0",
                f"fill -3 {y} -3 3 {y + 9} 3 air",
                f"fill -3 {y - 1} -3 3 {y - 1} 3 smooth_stone",
                "gamemode survival" if action in ("armor", "raise") else "gamemode creative",
                f"item replace entity @s weapon.mainhand with minecraft:{item}",
            ]:
                call("command", cmd)
                call("wait", 5)
            call("wait", 12)
            start = settle(call)
            assert int(start["player"]["origin_y"]) == base
            if action == "release":
                call("mouse", "right", "down")
                call("wait", 11)
                assert server()["using"] and call("status")["using"]
            elif action == "drop":
                assert start["held"] == {"item": "minecraft:diamond", "count": 23}
            else:
                assert start["held"] == {"item": "minecraft:" + item, "count": 1}
            db = sqlite3.connect(path.as_uri() + "?mode=rw", uri=True)
            try:
                db.execute("BEGIN IMMEDIATE")
                call("key", "space", "down")
                try:
                    call("wait", 14)
                    at_edge = call("status")["player"]
                    if action == "release":
                        call("mouse", "right", "up")
                    elif action == "drop":
                        call("key", "q", "tap")
                    else:
                        call("mouse", "right", "down")
                    call("wait", 4)
                    pending = call("status")
                    if action == "armor":
                        call("mouse", "right", "up")
                finally:
                    db.rollback()
                    call("key", "space", "up")
            finally:
                db.close()
            # The held frame can stay fully meshed while its inventory is
            # still speculative. Check the correction in the new frame.
            after = settle(call, at_origin=base + 128)
            guest = server()
            record(
                action,
                edge_y=at_edge["global_y"],
                old_origin=at_edge["origin_y"],
                new_origin=guest["origin_y"],
                client_origin=after["player"]["origin_y"],
                predicted=pending["held"],
                predicted_use=pending["using"],
                held=after["held"],
                client_use=after["using"],
                server_use=guest["using"],
            )
            assert int(at_edge["origin_y"]) == base and Decimal(at_edge["global_y"]) >= y + 1
            assert int(guest["origin_y"]) == base + 128
            if action == "raise":
                assert pending["using"], pending
                assert after["using"] and guest["using"], (after["using"], guest["using"])
                assert after["using"][0] == guest["using"]["slot"] == 0
                assert after["using"][1] > 0 and guest["using"]["ticks"] > 0
                call("mouse", "right", "up")
                call("wait", 10)
                assert not call("status")["using"] and not server()["using"]
            else:
                assert not after["using"] and not guest["using"]
            if action == "armor":
                assert not pending["held"]
                assert after["held"] == start["held"]
                call("command", "data get entity @s SelectedItem")
                call("wait", 8)
                assert "diamond_helmet" in call("chat-log", 1)["chat"][0]
            if action == "drop":
                assert pending["held"]["count"] == 22
                assert after["held"] == start["held"]
        call("save")
    with launch("after-drop") as (call, _, _sample):
        assert settle(call)["held"] == {"item": "minecraft:diamond", "count": 23}


def check_lodestone(launch, settle, capture, record):
    """Bind by hand. Retain the target through a different origin and an item transfer."""
    high = (1 << 207) + 224

    def command(call, line):
        call("command", line)
        call("wait", 5)

    def travel(call, y):
        command(call, "gamemode spectator")
        command(call, f"tp @s 0.5 {y} 2.5 180 29")
        position = settle(call, at_y=y)["player"]
        assert Decimal(position["global_y"]) == y
        return int(position["origin_y"])

    def probe(call, label, expected=True):
        # Query the authoritative held stack. The client receives only
        # the resulting block changes. Check an unrelated custom field too.
        pos = settle(call)["player"]["position"]
        assert call("status")["held"]["item"] == "minecraft:compass"
        outcomes = []
        for offset, path in [
            (1, '"minecraft:lodestone_tracker".target'),
            (2, '"minecraft:custom_data".preserve'),
        ]:
            command(call, f"setblock ~{offset} ~ ~ redstone_block")
            command(
                call,
                f"execute if data entity @s SelectedItem.components.{path} "
                f"run setblock ~{offset} ~ ~ emerald_block",
            )
            block = call("block", offset, int(pos[1]), 2)["block"]
            assert block in ("minecraft:emerald_block", "minecraft:redstone_block")
            outcomes.append(block == "minecraft:emerald_block")
        record(label, linked=outcomes[0], custom_field=outcomes[1])
        assert outcomes == [expected, True]

    with launch("binding", "--maxless") as (call, _, _sample):
        assert travel(call, 80) == 0
        for line in [
            "fill -3 80 -2 3 85 4 air",
            "fill -3 79 -2 3 79 4 smooth_stone",
            "setblock 0 80 0 lodestone",
            "clear @s",
            "item replace entity @s hotbar.0 with minecraft:compass[minecraft:custom_data={preserve:37}]",
            "gamemode survival",
        ]:
            command(call, line)
        call("select", 1)
        call("look", 180, 29)
        call("wait", 8)
        capture(call, "binding")
        call("mouse", "right", "click")
        call("wait", 12)
        probe(call, "bound")
        assert travel(call, 224) == 128
        probe(call, "still-bound-at-minus-48")
        travel(call, high)
        probe(call, "stone-unloaded")
        command(call, "setblock ~-1 ~ ~ barrel")
        command(
            call,
            "item replace block ~-1 ~ ~ container.0 from entity @s weapon.mainhand",
        )
        command(call, "clear @s")
        call("save")
    with launch("reopen") as (call, _, _sample):
        position = settle(call)["player"]
        assert Decimal(position["global_y"]) == high
        command(
            call,
            "item replace entity @s weapon.mainhand from block ~-1 ~ ~ container.0",
        )
        command(call, "item replace block ~-1 ~ ~ container.0 with air")
        probe(call, "returned-from-barrel")
        assert travel(call, 224) == 128
        command(call, "setblock 0 208 0 lodestone")
        probe(call, "two-stones")
        command(call, "setblock 0 80 0 air")
        call("wait", 18)
        probe(call, "broken-despite-decoy", False)


def _capacity_flight(call, settle, record, label, edge, end, *, returning=False):
    """Hold one movement key through the former signed address boundary."""
    outward = 1 if edge > 0 else -1
    step = -outward if returning else outward
    button = "space" if step > 0 else "shift"
    # On return, get the whole window back inside the old range. Outbound,
    # both the player and the origin must clear the edge by at least 16 strides.
    goal = step * (end - edge) if returning else 16 * 128

    def offsets(status):
        player = status["player"]
        # Avoid Python's decimal string-to-int limit. Subtract the exact
        # integer edge before doing any arithmetic on the small differences.
        origin = int(Decimal(player["origin_y"]) - edge)
        y = Decimal(player["global_y"]) - edge
        local = y - origin
        assert abs(local - Decimal(str(player["position"][1]))) < Decimal("0.00001")
        assert -192 <= local < 448
        return origin, y

    def reached(origin, y):
        return step * origin >= goal and step * y >= (0 if returning else goal)

    call("scroll-at", 100, 100, 36)
    call("wait", 8)
    first = call("status")
    origin, y = offsets(first)
    assert step * origin < 0 and step * y < 0
    origins = [origin]
    first_y = y
    started = time.perf_counter()
    call("key", button, "down")
    try:
        # Each control request is bounded. Shorter return samples keep the
        # original marker in range even when a handoff delays a response.
        for _ in range(48):
            call("wait", 40 if returning else 96)
            status = call("status")
            previous, previous_y = origin, y
            origin, y = offsets(status)
            change = step * (origin - previous)
            assert change >= 0 and change % 128 == 0, (previous, origin)
            assert step * (y - previous_y) >= 0, (previous_y, y)
            origins.append(origin)
            if reached(origin, y) or (len(origins) >= 6 and origins[-6] == origin):
                break
    finally:
        call("key", button, "up")
    seconds = time.perf_counter() - started
    call("wait", 50)
    final = settle(call, timeout=120)
    final_origin, final_y = offsets(final)
    record(
        "capacity-flight",
        direction=label,
        leg="return" if returning else "outbound",
        edge="-2^32719" if edge < 0 else "+2^32719",
        offsets_y=[str(first_y), str(final_y)],
        blocks=str(final_y - first_y),
        strides=step * (final_origin - origins[0]) // 128,
        held_ticks=status["ticks"] - first["ticks"],
        held_seconds=round(seconds, 3),
        origin_offsets=origins + [final_origin],
    )
    assert reached(origin, y) and reached(final_origin, final_y), (origin, y, final_origin, final_y)
    assert step * (final_y - y) >= 0 and step * (final_origin - origin) >= 0
    assert (final_origin - origin) % 128 == 0
    return final["player"]


def check_carry(launch, settle, capture, record, game, capacity):
    """Fly across the former text or binary boundary, then save and reopen."""
    import gzip
    import struct

    with launch("prepare", "--maxless") as (call, _, _sample):
        call("command", "gamemode spectator")
        call("command", "tp @s 0.5 100 0.5")
        call("wait", 10)
        assert settle(call)["player"]["origin_y"] == "0"
        call("save")
    # Only touch the player in the brand-new world this invocation created.
    # A normal teleport cannot seed an 8192-digit fixture. All movement,
    # world changes, edits, subsequent saves and reloads are performed by Horizon.
    (player_file,) = (game / "saves" / "Test" / "players" / "data").glob("*.dat")
    initial = gzip.decompress(player_file.read_bytes())
    key = b"\x08\x00\rMaxlessOrigin"

    def binary_origin(number, width):
        return (
            b"\x07"
            + key[1:]
            + struct.pack(">I", width)
            + number.to_bytes(width, "big", signed=True)
        )

    pos = b"\x09\x00\x03Pos\x06\x00\x00\x00\x03"
    assert initial.count(key + b"\x00\x010") == initial.count(pos) == 1
    pos_offset = initial.index(pos) + len(pos)
    assert struct.unpack_from(">ddd", initial, pos_offset) == (0.5, 100.0, 0.5)
    for label, sign, y, button, marker, target in [
        ("up", "", 221.125, "space", "emerald_block", 92),
        ("down", "-", 34.5, "shift", "gold_block", 161),
    ]:
        if capacity:
            # Start one stride inside the former last complete window.
            limit = 1 << (4090 * 8 - 1)
            edge = -limit if sign else limit
            end = -limit + 192 if sign else limit - 448
            anchor = end + 128 if sign else end - 128
            start = format(Decimal(anchor), "f")
            destination = format(Decimal(end), "f")
            assert len(destination.lstrip("-")) == 9850
            assert -limit <= end - 192 <= end + 447 < limit
            assert (end - 16 - 192 < -limit) if sign else (end + 16 + 447 >= limit)
            value = binary_origin(anchor, 4090)
        else:
            start = sign + "9" * 8189 + "872"
            destination = sign + "1" + "0" * 8192
            value = key + struct.pack(">H", len(start)) + start.encode("ascii")
        fixture = bytearray(initial)
        struct.pack_into(">d", fixture, pos_offset + 8, y)
        player_file.write_bytes(gzip.compress(fixture.replace(key + b"\x00\x010", value)))
        with launch(label) as (call, _, _sample):
            before = settle(call)["player"]
            assert before["origin_y"] == start and before["position"][1] == y
            call("command", f"setblock ~ ~-1 ~ minecraft:{marker}")
            call("wait", 10)
            assert call("block", 0, int(y) - 1, 0)["block"] == "minecraft:" + marker
            lines = call("chat-log", 6)["chat"]
            feedback = [line for line in lines if "...[" in line and "]..." in line]
            assert feedback and max(map(len, feedback)) < 140
            record("block-label", direction=label, feedback=feedback[0])
            call("key", button, "down")
            try:
                call("wait", 27)
            finally:
                call("key", button, "up")
            call("wait", 50)
            after = settle(call)["player"]
            assert after["origin_y"] == destination
            local = Decimal(after["global_y"]) - Decimal(destination)
            assert abs(local - Decimal(str(after["position"][1]))) < Decimal("0.00001")
            assert call("block", 0, target, 0)["block"] == "minecraft:" + marker
            call("key", "f3", "tap")
            call("wait", 9)
            capture(call, label + "-carry")
            saved_target, saved_marker = target, marker
            if capacity:
                after = _capacity_flight(call, settle, record, label, edge, end)
                destination = after["origin_y"]
                local = Decimal(after["global_y"]) - Decimal(destination)
                assert 32 <= local < 224
                saved_target = int(local) - 1
                saved_marker = "lapis_block" if sign else "diamond_block"
                call("command", f"setblock ~ ~-1 ~ minecraft:{saved_marker}")
                call("wait", 10)
                assert call("block", 0, saved_target, 0)["block"] == "minecraft:" + saved_marker
                capture(call, label + "-beyond")
            call("save")
        if capacity:
            # Inspect the closed save without rewriting it. A cursor that
            # only displays a large coordinate is not evidence of persistence.
            wide = int(Decimal(destination))
            assert wide < -limit or wide >= limit
            saved = gzip.decompress(player_file.read_bytes())
            assert saved.count(binary_origin(wide, 4091)) == 1
            record("capacity-save", direction=label, signed_bytes=4091, origin_offset=wide - edge)
        # No edits between this point and restart. Compare every global digit.
        with launch(label + "-reload") as (call, _, _sample):
            reloaded = settle(call)["player"]
            assert reloaded["origin_y"] == destination
            assert reloaded["global_y"] == after["global_y"]
            assert abs(local - Decimal(str(reloaded["position"][1]))) < Decimal("0.00001")
            assert call("block", 0, saved_target, 0)["block"] == "minecraft:" + saved_marker
            record(
                "carried",
                direction=label,
                digits=len(destination.lstrip("-")),
                marker=saved_marker,
                local_y=str(local),
                restored=True,
            )
            if capacity:
                # Skip only the long stretch wholly beyond the old range.
                # Return across the actual boundary by keyboard in both cases.
                outside = end + (-4 if sign else 4) * 128
                aim = Decimal(outside - edge) + Decimal("128.5")
                delta = aim - (Decimal(reloaded["global_y"]) - edge)
                call("command", f"tp @s ~ ~{delta:.10f} ~")
                call("wait", 16)
                ready = settle(call, timeout=120)["player"]
                assert Decimal(ready["origin_y"]) == outside
                assert abs(Decimal(ready["global_y"]) - edge - aim) < Decimal("0.00001")
                returned = _capacity_flight(call, settle, record, label, edge, end, returning=True)
                old_target = int(y) - 1 - int(Decimal(returned["origin_y"]) - anchor)
                assert -192 <= old_target < 448, old_target
                assert call("block", 0, old_target, 0)["block"] == "minecraft:" + marker
                record(
                    "capacity-return",
                    direction=label,
                    marker=marker,
                    local_block_y=old_target,
                    shortcut_blocks=f"{delta:.10f}",
                    shortcut_end_offset=str(aim),
                )

    if capacity:
        # The recovery harness copies this closed save for its --wide case.
        path = game / "saves" / "Test" / "maxless" / "terrain.sqlite3"
        db = sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)
        try:
            prefixes = db.execute("SELECT count(*) FROM prefixes").fetchone()[0]
        finally:
            db.close()
        assert prefixes > 0, "No wide addresses saved"
        record("capacity-fixture", prefixes=prefixes)


def check_facing(launch, settle, record):
    """Two different positions can have exactly the same Y inside their windows."""
    import math

    with launch("facing", "--maxless") as (call, _, _sample):
        call("command", "gamemode spectator")
        call("wait", 6)
        high = 1 << 207
        for height, point in [
            ("1000", "104"),
            ("104", "1000"),
            (f"{high + 100}.125", f"{high + 101}.125"),
            (f"{-high + 100}.125", f"{-high + 99}.125"),
            (f"{high + 101}.25", f"{-high + 101}.25"),
        ]:
            call("command", f"tp @s 0.5 {height} 0.5 facing 1.5 {point} 0.5")
            call("wait", 18)
            state = settle(call)
            player = state["player"]
            expected = -math.degrees(math.atan2(float(Decimal(point) - Decimal(height)), 1.0))
            record(
                "look",
                height=height,
                target=point,
                actual=player["global_y"],
                yaw=state["yaw"],
                pitch=state["pitch"],
                expected=expected,
            )
            assert Decimal(player["global_y"]) == Decimal(height)
            assert abs(state["yaw"] + 90) < 0.01
            assert abs(state["pitch"] - expected) < 0.01


def check_limits(call, settle, capture, record):
    """The menu's optional boundaries must exist physically and constrain spectator flight."""
    call("command", "gamemode spectator")
    for edge, key, step in [(512, "space", 1), (-512, "shift", -1)]:
        name = "floor" if edge < 0 else "ceiling"
        inside = edge - 2 * step
        call("command", f"tp @s 0.5 {inside} 0.5")
        call("wait", 30)
        before = settle(call)["player"]
        assert Decimal(before["global_y"]) == inside, before
        local = edge - int(before["origin_y"])

        def probe(y):
            return call("block", 0, y, 0)["block"]

        assert probe(local) == "minecraft:bedrock"
        assert probe(local + step) == "minecraft:air"
        call("command", f"setblock 0 {edge} 0 minecraft:diamond_block")
        feedback = call("command", f"tp @s 0.5 {edge + step} 0.5").get("chat", [])
        call("wait", 6)
        assert Decimal(call("status")["player"]["global_y"]) == inside
        assert probe(local) == "minecraft:bedrock"
        # Relative coordinates are resolved only at execution time. Verify
        # they cannot mutate the protected skin or the space beyond it.
        call("command", f"setblock ~ ~{2 * step} ~ air")
        call("command", f"setblock ~ ~{3 * step} ~ gold_block")
        call("command", f"fill ~-1 ~{step} ~-1 ~1 ~{4 * step} ~1 iron_block")
        call("wait", 6)
        assert probe(local) == "minecraft:bedrock"
        assert probe(local + step) == "minecraft:air"
        call("key", key, "down")
        try:
            call("wait", 28)
        finally:
            call("key", key, "up")
        call("wait", 20)
        after = settle(call)["player"]
        assert 0 < step * (edge - Decimal(after["global_y"])) < 8, after
        assert probe(edge - int(after["origin_y"])) == "minecraft:bedrock"
        call("command", f"fill 0 {edge - step} 0 0 {edge - 6 * step} 0 air")
        call("command", f"tp @s 0.5 {edge - 4 * step} 0.5")
        call("wait", 10)
        call("command", "gamemode creative")
        call("look", 0, -90 * step)
        call("wait", 4)
        aimed = call("looking-at").get("block") or {}
        assert aimed.get("pos") == [0, local, 0], aimed
        call("mouse", "left", "click")
        call("wait", 12)
        assert probe(local) == "minecraft:bedrock"
        record(name, before=before, after=after, rejected=feedback, protected_block=aimed)
        capture(call, name)
        call("command", "gamemode spectator")


def check_motion(call, sample, capture, record):
    """Measure natural falling and a controlled flight under a changing origin."""

    def command(text):
        call("command", text)

    command("gamemode spectator")
    command("tp @s 0.5 90 0.5")
    call("wait", 18)
    command("fill -7 82 -7 7 82 7 smooth_stone")
    command("tp @s 0.5 520.5 0.5")
    call("wait", 35)
    command("effect give @s minecraft:resistance 180 9 true")
    call("wait", 4)
    command("gamemode survival")
    fall = sample("fall", 206)
    shifts = [
        row["origin"]
        for i, row in enumerate(fall)
        if not i or row["origin"] != fall[i - 1]["origin"]
    ]
    # Gravity accelerates the falling player towards terminal velocity. A second
    # absolute teleport at each transition used to set their velocity to zero.
    resets = [
        (a, b)
        for a, b in itertools.pairwise(fall)
        if not b["ground"] and b["y"] > 83.5 and b["vy"] > a["vy"] + 0.10
    ]
    landed = fall[-1]
    record(
        "drop",
        origins=shifts,
        peak_downward=min(p["vy"] for p in fall),
        resets=resets,
        landed=landed,
    )
    capture(call, "after-drop")
    assert shifts == [384, 256, 128, 0], shifts
    assert not resets, resets
    assert landed["ground"] and landed["y"] == 83 and landed["hp"] == 20, landed

    # Use real interactions to equip and board the mount. It must still be
    # steerable after the server recreates its entity with a different ID.
    command("gamemode spectator")
    command("tp @s 0.5 100 0.5 0 0")
    call("wait", 25)
    command("fill -7 214 -7 7 214 7 smooth_stone")
    command("tp @s 0.5 215 0.5 0 0")
    call("wait", 12)
    command("gamemode survival")
    call("wait", 4)
    command("item replace entity @s weapon.mainhand with minecraft:white_harness")
    command(
        'summon minecraft:happy_ghast 0.5 215 3.2 {Tags:["MaxlessRide"],PersistenceRequired:1b}'
    )
    call("wait", 3)

    def mounts():
        return [
            m
            for m in call("mobs", 28)["near"]
            if m["kind"].endswith("happy_ghast") and m["health"] > 0
        ]

    found = mounts()
    assert len(found) == 1, found
    for item in ("white_harness", "air"):
        command(f"item replace entity @s weapon.mainhand with minecraft:{item}")
        call("wait", 2)
        mob = mounts()[0]
        x, y, z = mob["pos"]
        if abs(x - 0.5) > 0.48 or abs(z - 3.2) > 0.48:
            command(f"tp @s {x:.2f} 215 {z - 2.7:.2f} 0 0")
            call("wait", 1)
        call("look-at", x, y + 2, z)
        call("mouse", "right", "click")
        call("wait", 5)
    call("wait", 10)
    assert call("status").get("riding") == found[0]["id"], "Failed to board the test mount"
    call("look", 0, -10)
    call("wait", 4)
    capture(call, "mounted-before")
    call("key", "space", "down")
    try:
        # Keep the full flight sample even when a slow save holds the rider.
        ride = sample("mounted", 95, seated=True)
    finally:
        call("key", "space", "up")
    call("wait", 8)
    capture(call, "mounted-after")
    final = call("status")
    remaining = mounts()
    # A roaming mount can pull the rider upward just as easily as down.
    # Normalize by ticks because status samples can miss a frame during I/O.
    resumed = [
        (b["y"] - a["y"]) / (b["tick"] - a["tick"])
        for a, b in itertools.pairwise(ride)
        if a["origin"] == b["origin"] == 128
        and a["riding"] is not None
        and a["riding"] == b["riding"]
        and b["tick"] > a["tick"]
    ]
    remounts = [
        (b["y"] - a["y"]) / max(1, b["tick"] - a["tick"])
        for a, b in itertools.pairwise(ride)
        if b["origin"] == 128 and b["riding"] is not None
        and (a["origin"] != b["origin"] or a["riding"] != b["riding"])
    ]
    record(
        "mounted-flight",
        remount_speed=remounts,
        initial=ride[0],
        final=ride[-1],
        instances=len(remaining),
        resumed_speed=resumed[:3],
        unmounted_samples=sum(p["riding"] is None for p in ride),
        largest_drop=max(0, max(a["y"] - b["y"] for a, b in itertools.pairwise(ride))),
    )
    # A temporary gap must neither drop the rider nor teleport it upward.
    assert len(remounts) == 1 and remounts[0] <= 0.105, remounts
    assert all(b["y"] >= a["y"] - 0.10 for a, b in itertools.pairwise(ride))
    assert ride[0]["origin"] == 0 and ride[-1]["origin"] == 128
    # Space has been held for more than 70 ticks. The uninterrupted
    # harnessed ghast climbs at about 0.09 blocks per tick by this point.
    assert len(resumed) >= 3 and all(0.075 <= v <= 0.105 for v in resumed[:3]), resumed[:3]
    assert max(p["y"] for p in ride) > 226 and len(remaining) == 1, ride[-1]
    assert final.get("riding") == remaining[0]["id"], "Player lost their seat"
    assert final["player"]["health"] == 20
    call("key", "shift", "down")
    call("wait", 9)
    call("key", "shift", "up")
    call("wait", 3)
    assert call("status").get("riding") is None
    record("dismounted")


def check_cruise(call, sample, settle, capture, record, measure, process, expedition):
    """Fly continuously through multiple levels without teleporting between samples."""
    call("command", "gamemode spectator")
    call("command", "tp @s 0.5 100 0.5 -35 20")
    call("wait", 30)
    settle(call)
    call("command", "setblock 2 100 0 minecraft:amethyst_block")
    call("command", "effect give @s minecraft:night_vision 1800 0 true")
    call("wait", 15)
    # Turn the normal spectator wheel up to its in-game limit. Shorter
    # traces keep each observation period within its time budget.
    if expedition:
        call("scroll-at", 100, 100, 36)
        call("wait", 8)
    measure(call, process, "initial")
    legs = (7, 14, 7) if expedition else (2, 3, 1)
    for name, key, count in [
        ("descent", "shift", legs[0]),
        ("ascent", "space", legs[1]),
        ("return", "shift", legs[2]),
    ]:
        start = time.perf_counter()
        rows = []
        call("key", key, "down")
        try:
            for part in range(count):
                trace = sample(f"{name}-{part}", 240 if expedition else 560)
                rows.extend(trace)
        finally:
            call("key", key, "up")
        elapsed = time.perf_counter() - start
        sign = 1 if key == "space" else -1
        edges = [(a, b) for a, b in itertools.pairwise(rows) if a["origin"] != b["origin"]]
        reverse = [(a, b) for a, b in itertools.pairwise(rows) if (b["y"] - a["y"]) * sign < -0.01]
        changes = [round((b["y"] - a["y"]) * sign, 5) for a, b in edges]
        record(
            name,
            y_range=[rows[0]["y"], rows[-1]["y"]],
            transitions=len(edges),
            edge_travel=changes,
            backwards=len(reverse),
            minimum_columns=min(x["chunks"] for x in rows),
            seconds=elapsed,
            ticks=rows[-1]["tick"] - rows[0]["tick"],
        )
        if expedition:
            assert (rows[-1]["y"] - rows[0]["y"]) * sign > 600 * count
        assert len(edges) >= count * 2, "Not enough continuous transitions"
        assert all(b["origin"] - a["origin"] == sign * 128 for a, b in edges), edges
        assert all(row["chunks"] > 0 and -192 <= row["y"] - row["origin"] < 448 for row in rows)
        assert not reverse, reverse[:2]
        call("wait", 20)
        measure(call, process, name + "-settled")
        capture(call, name)
    call("command", "tp @s 0.5 100 0.5")
    call("wait", 30)
    player = settle(call)["player"]
    assert Decimal(player["global_y"]) == 100, player
    local = 100 - int(player["origin_y"])
    assert call("block", 2, local, 0)["block"] == "minecraft:amethyst_block"
    record("cruise-finished", recovered_marker=True)


def check_survival(call, sample, settle, capture, record):
    """Mine, climb and take fall damage with ordinary survival movement."""

    def command(text, ticks=4):
        call("command", text)
        call("wait", ticks)

    def at(y):
        player = call("status")["player"]
        assert abs(Decimal(player["global_y"]) - y) < Decimal("0.001"), player
        return int(player["origin_y"])

    command("effect give @s night_vision 900 0 true")
    bottom = -(2**64)
    command("gamemode spectator")
    command(f"tp @s 0.5 {bottom + 100} 0.5", 22)
    settle(call)
    assert at(bottom + 100) == bottom
    command(f"fill -2 {bottom + 25} -2 2 {bottom + 41} 2 air")
    command(f"fill -2 {bottom + 25} -2 2 {bottom + 25} 2 smooth_stone")
    command(f"fill 0 {bottom + 26} 0 0 {bottom + 34} 0 stone")
    command(f"tp @s 0.5 {bottom + 35} 0.5 0 90")
    command("gamemode survival", 12)
    command("give @s diamond_pickaxe", 8)
    call("select", "diamond_pickaxe")
    blocks = []
    for y in range(bottom + 34, bottom + 27, -1):
        origin = at(y + 1)
        local = y - origin
        assert call("block", 0, local, 0)["block"] == "minecraft:stone"
        outcome = call("break", 0, local, 0, "--timeout", 8)
        call("wait", 14)
        after = at(y)
        assert call("block", 0, y - after, 0)["block"] == "minecraft:air"
        blocks.append({"broken_at": y, "origin": after, "drops": outcome["drops"]})
    assert blocks[0]["origin"] == bottom and blocks[-1]["origin"] == bottom - 128
    assert call("status")["player"]["on_ground"]
    record("survival-shaft", blocks=blocks)
    capture(call, "shaft")

    # Compare the same unprotected drop inside one window and across its edge.
    falls = []
    for top in (115, 35):
        command("gamemode spectator")
        command("tp @s 0.5 100 0.5", 20)
        command(f"fill -2 {top - 10} -2 2 {top + 4} 2 air")
        command(f"fill -2 {top - 10} -2 2 {top - 10} 2 stone")
        command(f"tp @s 0.5 {top} 0.5")
        command("effect give @s instant_health 1 6 true", 8)
        assert at(top) == 0
        command("gamemode survival")
        trace = sample(f"drop-{top}", 18)
        landed = trace[-1]
        assert abs(landed["y"] - (top - 9)) < 0.001 and landed["ground"], landed
        # Damage can arrive a tick after the feet hit the ground. Measure
        # the minimum before natural regeneration, which uses saturation.
        assert trace[0]["hp"] == 20
        hurt = min(row["hp"] for row in trace if row["ground"])
        falls.append({"top": top, "hp": hurt, "origin": landed["origin"]})
    record("fall-damage", drops=falls)
    assert falls[0]["origin"] == 0 and falls[1]["origin"] == -128
    assert falls[0]["hp"] == falls[1]["hp"] == 14, falls

    # The attached ladder is above Y=2^64. Measure only
    # the delta in floating point and keep the origin as an integer.
    base = 2**64
    command("gamemode spectator")
    command(f"tp @s 0.5 {base + 100} 0.5", 28)
    settle(call)
    assert at(base + 100) == base
    command(f"fill -2 {base + 219} -2 2 {base + 247} 2 air")
    command(f"fill -2 {base + 219} -2 2 {base + 219} 2 smooth_stone")
    command(f"fill 0 {base + 220} 1 0 {base + 245} 1 oak_planks")
    command(f"fill 0 {base + 220} 0 0 {base + 245} 0 ladder[facing=north]")
    command(f"tp @s 0.5 {base + 220} 0.38 0 -25", 10)
    command("gamemode survival", 8)
    assert call("block", 0, 225, 0)["block"] == "minecraft:ladder"
    call("key", "w", "down")
    try:
        climb = sample("climb", 38, base)
    finally:
        call("key", "w", "up")
    record("ladder", base_y=str(base), start=climb[0], finish=climb[-1])
    capture(call, "ladder")
    assert climb[0]["origin"] == base and climb[-1]["origin"] == base + 128
    assert climb[-1]["y"] > 228 and climb[-1]["hp"] >= climb[0]["hp"]


def check_stall(call, sample, settle, record, game):
    """Delay only this world's outgoing SQLite transaction during flight."""
    for command in (
        "gamemode spectator",
        "tp @s 0.5 222.5 0.5",
        "setblock 1 210 0 amethyst_block",
    ):
        call("command", command)
        call("wait", 6)
    before = settle(call)["player"]
    assert int(before["origin_y"]) == 0
    path = game / "saves" / "Test" / "maxless" / "terrain.sqlite3"
    assert path.is_file()
    db = sqlite3.connect(path.as_uri() + "?mode=rw", uri=True)
    try:
        # The game is allowed to wait five seconds. One second already
        # exceeds its normal movement reconciliation distance at flight speed.
        db.execute("BEGIN IMMEDIATE")
        call("key", "space", "down")
        try:
            start = time.monotonic()
            blocked = sample("blocked", 16)
            seconds = time.monotonic() - start
            db.rollback()
            resumed = sample("resumed", 24)
        finally:
            call("key", "space", "up")
    finally:
        db.close()
    trace = blocked + resumed
    assert all(row["chunks"] and row["origin"] == 0 for row in blocked)
    assert seconds >= 0.75 and max(row["y"] for row in blocked) >= 224
    assert resumed[-1]["origin"] == 128 and resumed[-1]["y"] > 229
    reverse = max(a["y"] - b["y"] for a, b in itertools.pairwise(trace))
    record(
        "resume-after-stall",
        held_seconds=seconds,
        largest_reverse=max(0, reverse),
        blocked_last=blocked[-1],
        resumed_last=resumed[-1],
    )
    assert reverse < 0.01, "Flight moved backwards after the writer resumed"
    call("wait", 14)
    assert call("block", 1, 82, 0)["block"] == "minecraft:amethyst_block"


def check_respawn_checkpoint(launch, settle, interrupt, record, keep):
    """A departing player's discarded body must not be their last checkpoint."""
    item = "minecraft:diamond"

    def count(call):
        return call("inventory")["counts"].get(item, 0)

    def commands(call, *lines):
        for line in lines:
            call("command", line)
            call("wait", 6)

    def visit(call):
        commands(call, "gamemode spectator", "tp @s 0.5 1100 0.5")
        p = settle(call)["player"]
        assert Decimal(p["global_y"]) == 1100
        y = 1100 - int(p["origin_y"])
        commands(call, "gamemode survival")
        call("wait", 16)
        return y

    def barrel(call, y):
        call("interact", 0, y, 1)
        call("wait", 8)
        slots = call("screen", timeout=15)["slots"]
        slot = next(s for s in slots if s.get("slot") == 300)
        return slot.get("count", 0) if slot.get("item") == item else 0

    with launch("start", "--maxless") as (call, process, _):
        commands(
            call,
            "difficulty peaceful",
            "gamemode spectator",
            "gamerule keep_inventory " + str(keep).lower(),
            "tp @s 0.5 85 0.5",
            "fill -3 84 -3 3 84 3 smooth_stone",
            "fill -3 85 -3 3 89 3 air",
            "spawnpoint @s 0 85 0",
            "tp @s 0.5 1100 0.5",
        )
        settle(call)
        commands(
            call,
            "fill -10 1099 -10 10 1099 10 smooth_stone",
            "fill -10 1100 -10 10 1114 10 air",
            "setblock 0 1100 1 barrel",
            "item replace block 0 1100 1 container.0 with minecraft:diamond 7",
            "gamemode survival",
        )
        call("wait", 16)
        block_y = 1100 - int(settle(call)["player"]["origin_y"])
        if keep:
            call("save")
        assert count(call) == 0 and barrel(call, block_y) == 7
        call("click-slot", 300, "shift")
        call("wait", 10)
        call("close")
        call("wait", 8)
        assert count(call) == 7
        if not keep:
            call("save")
        commands(call, "kill @s")
        call("wait", 28)
        assert call("status")["screen"] == "dead"
        call("click", "respawn")
        call("wait", 32)
        respawned = settle(call)["player"]
        assert Decimal(respawned["global_y"]) == 85 and respawned["health"] > 0
        assert count(call) == (7 if keep else 0)
        record("alive", keep=keep, player=respawned, held=count(call))
        interrupt(process)

    with launch("reopen") as (call, _, _):
        p = settle(call)["player"]
        carried = count(call)
        record("recovered", keep=keep, player=p, carried=carried)
        block_y = visit(call)
        if not keep:
            commands(call, "tp @e[type=minecraft:item,distance=..10] @s")
        call("wait", 58)
        stored = barrel(call, block_y)
        final = count(call)
        record("total", keep=keep, carried=carried, after_return=final, stored=stored)
        assert Decimal(p["global_y"]) == 85 and carried == (7 if keep else 0)
        assert (final, stored) == (7, 0)


def check_checkpoint(launch, settle, interrupt, record):
    """An interrupted handoff must not erase or duplicate an inventory transfer."""
    item = "minecraft:diamond"

    def count(call):
        return call("inventory")["counts"].get(item, 0)

    def barrel(call):
        call("command", "gamemode spectator")
        call("command", "tp @s 0.5 210 0.5")
        call("wait", 15)
        y = 210 - int(settle(call)["player"]["origin_y"])
        call("command", "gamemode survival")
        call("wait", 12)
        call("interact", 0, y, 1)
        call("wait", 8)
        slots = call("screen", timeout=15)["slots"]
        slot = next(s for s in slots if s.get("slot") == 300)
        return slot.get("count", 0) if slot.get("item") == item else 0

    def checkpoint_position(call, destination, stage):
        # The solo writer has retired and the player is stationary. A reload
        # may use another frame but must restore the same absolute position.
        position = settle(call)["player"]
        carried = count(call)
        record(stage, player=position, carried=carried)
        origin = int(position["origin_y"])
        local = Decimal(str(position["position"][1]))
        bottom = position["window_min_y"]
        assert bottom <= local < bottom + position["window_height"], position
        assert Decimal(position["global_y"]) == destination == origin + local, position
        return origin, carried

    def leave(call, process, destination):
        call("close")
        call("wait", 8)
        call("command", "gamemode spectator")
        call("wait", 6)
        call("command", f"tp @s 0.5 {destination} 0.5")
        call("wait", 14)
        origin, _ = checkpoint_position(call, destination, "interrupt-after-arrival")
        assert abs(origin) >= 128
        interrupt(process)

    near, far = 226, -(2**65)
    with launch("take", "--maxless") as (call, process, _):
        for text in (
            "gamemode spectator",
            "tp @s 0.5 210 0.5",
            "fill -2 209 -2 2 209 2 smooth_stone",
            "fill -2 210 -2 2 213 2 air",
            "setblock 0 210 1 barrel",
            "item replace block 0 210 1 container.0 with minecraft:diamond 7",
            "gamemode survival",
        ):
            call("command", text)
            call("wait", 3)
        call("wait", 15)
        call("save")
        assert count(call) == 0 and barrel(call) == 7
        call("click-slot", 300, "shift")
        call("wait", 8)
        assert count(call) == 7
        leave(call, process, near)
    with launch("put") as (call, process, _):
        _, carried = checkpoint_position(call, near, "withdrawal-position")
        stored = barrel(call)
        record("withdrawal-recovered", carried=carried, stored=stored)
        assert (carried, stored) == (7, 0), (carried, stored)
        inventory = call("inventory")
        slot = next(
            s["slot"] for s in inventory["main"] + inventory["hotbar"] if s.get("item") == item
        )
        call("click-slot", slot, "shift")
        call("wait", 8)
        assert count(call) == 0
        leave(call, process, far)
    with launch("verify") as (call, _, _sample):
        _, carried = checkpoint_position(call, far, "deposit-position")
        stored = barrel(call)
        record("deposit-recovered", carried=carried, stored=stored)
        assert (carried, stored) == (0, 7), (carried, stored)


def check_construction(launch, settle, capture, record):
    """Build beyond a resident window in both directions, then inspect every cell after restart."""
    height = 2048
    sites = [(2**207, "cyan_stained_glass"), (-(2**207), "orange_stained_glass")]

    def visit(call, y):
        call("command", f"tp @s 0.5 {y} 0.5 0 -85")
        call("wait", 15)
        player = settle(call)["player"]
        assert Decimal(player["global_y"]) == y, player
        return int(player["origin_y"])

    def inspect(call, bottom, offset, length, origin, material, phase):
        lo = bottom + offset - origin
        hi = lo + length - 1
        assert -192 <= lo <= hi < 448, (lo, hi)
        # One non-air wall all the way round. The hollow 3x3 and lamp
        # pairs every eight native sections are part of the oracle.
        got = call("blocks", -2, lo, -2, 2, hi, 2)
        found = {(x, y, z): block for x, y, z, block in got["blocks"]}
        for y in range(lo, hi + 1):
            layer = y + origin - bottom
            for z in range(-2, 3):
                for x in range(-2, 3):
                    if x == 0 and z == -2 and layer % 128 in (63, 64):
                        target = "minecraft:sea_lantern"
                    elif abs(x) == 2 or abs(z) == 2:
                        target = "minecraft:" + material
                    else:
                        target = None
                    actual = found.get((x, y, z))
                    assert actual == target, (phase, x, y + origin, z, actual, target)
        record(
            phase,
            base=str(bottom),
            offset=offset,
            origin=str(origin),
            length=length,
            checked=25 * length,
            blocks=got["counts"],
        )

    def check_excavation(call, start, origin):
        # An unvisited deep interval would contain rock. Air must win after
        # unloading the whole column, even when every section was emptied.
        for part in range(0, 128, 32):
            local = start + part - origin
            assert call("block", 16, local, 0)["loaded"]
            assert not call("blocks", 16, local, 0, 31, local + 31, 15)["blocks"]
        record("excavated-air", start=str(start), origin=str(origin), checked=32768)

    with launch("build", "--maxless", "--maxless-spacing", "512") as (call, _, _sample):
        call("command", "gamemode spectator")
        call("command", "time set noon")
        call("command", "weather clear")
        call("command", "effect give @s minecraft:night_vision 1200 0 true")
        call("wait", 10)
        for base, material in sites:
            for offset in range(0, height, 512):
                start = base + offset
                end = start + 511
                origin = visit(call, start + 256)
                call("command", f"fill -2 {start} -2 2 {end} 2 {material}")
                call("command", f"fill -1 {start} -1 1 {end} 1 air")
                for y in range(start + 63, end, 128):
                    call("command", f"fill 0 {y} -2 0 {y + 1} -2 sea_lantern")
                call("wait", 18)
                inspect(call, base, offset, 512, origin, material, "built")
                if base < 0 and offset == 0:
                    low = start + 64
                    local = low - origin
                    before = call("blocks", 16, local, 0, 31, local + 15, 15)
                    assert len(before["blocks"]) > 512, before["counts"]
                    record("before-excavation", first_section=before["counts"])
                    call("command", f"fill 16 {low} 0 31 {low + 127} 15 air")
                    call("wait", 20)
                    check_excavation(call, low, origin)
            call("key", "f1", "tap")
            call("wait", 8)
            capture(call, "shaft-high" if base > 0 else "shaft-deep")
            call("key", "f1", "tap")
        call("save", timeout=90)
    with launch("inspect") as (call, _, _sample):
        # 384 does not divide 512. Several reads straddle different build
        # batches and have a different local origin from both writers.
        call("command", "gamemode spectator")
        for base, material in sites:
            for offset in reversed(range(0, height, 384)):
                length = min(384, height - offset)
                origin = visit(call, base + offset + length // 2)
                inspect(call, base, offset, length, origin, material, "reloaded")
                if base < 0 and offset == 0:
                    check_excavation(call, base + 64, origin)
        record(
            "construction-complete",
            columns=len(sites),
            height=height,
            checked_after_reload=2 * height * 25 + 32768,
        )


def check_standard(call, record):
    """Capture a reference under the stock build and compare the same standard seed on the fork."""
    from hashlib import sha256

    rows = []
    for x, z in [(-16, -16), (-16, 0), (0, -16), (0, 0)]:
        for y in range(-64, 320, 32):
            bounds = [x, y, z, x + 15, y + 31, z + 15]
            data = call("blocks", *bounds)
            light = call("light", *bounds)
            for channel in ("sky", "block"):
                assert len(light[channel]) == 8192 and "." not in light[channel]
            states = json.dumps(data["blocks"], separators=(",", ":")).encode()
            rows.append(
                {
                    "min": bounds[:3],
                    "non_air": len(data["blocks"]),
                    "states": sha256(states).hexdigest(),
                    "sky": sha256(light["sky"].encode()).hexdigest(),
                    "block": sha256(light["block"].encode()).hexdigest(),
                }
            )
    record("standard-terrain", cells=8192 * len(rows), samples=rows)
    # Commands in regular worlds keep their public dimension and height.
    for y in (-64, 319):
        call("command", f"execute in minecraft:overworld run setblock 2 {y} 2 gold_block")
        call("wait", 6)
        block = call("block", 2, y, 2)
        assert block["loaded"] and block["block"] == "minecraft:gold_block", block
    call("command", "fill 2 319 2 2 320 2 diamond_block")
    call("command", "fill 2 -65 2 2 -64 2 diamond_block")
    call("wait", 10)
    for y in (-64, 319):
        assert call("block", 2, y, 2)["block"] == "minecraft:gold_block"
    record("standard-bounds", unchanged=[-64, 319])


@contextmanager
def control(ctl, endpoint, game, env):
    """Keep one ordered controller per game, including during keyboard flight."""
    # Starting a new process at every sample can miss an entire frame change
    # on a busy disk. Script mode also carries long addresses via stdin on Windows.
    cmd = [ctl, "--socket", endpoint, "script", "--keep-going"]
    with ThreadPoolExecutor(max_workers=1) as io, subprocess.Popen(
        cmd, cwd=game, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE
    ) as child:
        def exchange(line):
            child.stdin.write(line)
            child.stdin.flush()
            return child.stdout.readline()

        def call(*words, timeout=120):
            line = shlex.join(map(str, words))
            if "\n" in line or "\r" in line:
                raise ValueError("Expected one control command")
            try:
                raw = io.submit(exchange, (line + "\n").encode("utf8")).result(timeout)
            except TimeoutError as exc:
                # Never send another command after an unanswered request.
                child.kill()
                raise subprocess.TimeoutExpired(words[:1], timeout) from exc
            except OSError as exc:
                raise RuntimeError(f"{words[0]}: controller closed") from exc
            if not raw:
                raise RuntimeError(f"{words[0]}: no response from controller")
            answer = json.loads(raw)
            if "error" in answer:
                raise RuntimeError(f"{words[0]}: {answer}")
            return answer

        try:
            yield call
        finally:
            try:
                child.stdin.close()
                child.wait(timeout=10)
            except (OSError, subprocess.TimeoutExpired):
                child.kill()


def run(args):
    exe = ".exe" if os.name == "nt" else ""
    client, ctl = [args.bins.resolve() / (name + exe) for name in ("horizon-client", "horizon-ctl")]
    resources = args.resources.resolve()
    out = args.out.resolve()
    out.mkdir(exist_ok=False, parents=True)
    game = out / "game"
    game.mkdir()
    ordinary = args.mode in ("baseline", "vanilla")
    fps = "" if ordinary or args.mode == "maxless" else "maxFps:30\n"
    if args.mode == "vertical-view":
        fps += 'renderClouds:"false"\n'
    (game / "options.txt").write_text(f"version:5023\ntutorialStep:none\n{fps}", encoding="utf8")
    report = {
        "mode": args.mode,
        "seed": args.seed,
        "distance": args.distance,
        "observations": [],
    }

    def record(name, **fields):
        # Preserve evidence of a complete binary address without writing a
        # fresh pair of megabytes for every status update in the report.
        if isinstance(player := fields.get("player"), dict) and (raw := player.get("origin_hex")):
            snapshot = dict(player)
            snapshot.pop("origin_hex")
            snapshot["origin_hex_sha256"] = hashlib.sha256(raw.encode()).hexdigest()
            fields["player"] = snapshot
        report["observations"].append(dict(name=name, **fields))
        (out / "report.json").write_text(json.dumps(report, indent=2), encoding="utf8")
        print(name, json.dumps(fields)[:400], flush=True)

    interrupted = None

    def interrupt(process):
        nonlocal interrupted
        # Only the process created by this context, using the brand-new test
        # world above. No process lookup, existing folder or real saves.
        assert args.mode in ("checkpoint", "revive-keep", "revive-drop", "save-lock", "parked-save")
        assert process.poll() is None
        process.kill()
        interrupted = process
        assert process.wait(timeout=30) != 0

    @contextmanager
    def launch(name, *options, other_dimension=None):
        home = Path(tempfile.mkdtemp(prefix=name + "-", dir=out))
        env = game_env(home)
        if args.mode in ("exact-return", "endpoints", "imports"):
            env["HORIZON_TEST_PRIVATE_CLIPBOARD"] = "1"
        endpoint = home / "control.json"
        cmd = [
            client,
            "--game-dir",
            game,
            "--resources",
            resources,
            "--headless"
            if args.mode in ("circuits", "supports", "split-leads", "biome-boundary", "dive")
            else "--offscreen",
            "--control-socket",
            endpoint,
            "--width",
            "1920" if args.full_hd else "1280",
            "--height",
            "1080" if args.full_hd else "720",
            "--world",
            "Test",
            "--seed",
            str(args.seed),
            "--creative",
            "--render-distance",
            str(args.distance),
            "--name",
            "MaxlessTest",
            *options,
        ]
        start = time.perf_counter()
        with (home / "runtime.log").open("wb") as log, control(ctl, endpoint, game, env) as call:
            process = subprocess.Popen(cmd, cwd=game, env=env, stdout=log, stderr=log)

            def sample(label, count, base=0, *, seated=False):
                trace = []
                deadline = time.monotonic() + 180
                remaining = count + 1
                while remaining:
                    if trace:
                        call("wait", 1, timeout=max(0, deadline - time.monotonic()))
                    state = call("status", timeout=max(0, deadline - time.monotonic()))
                    if player := state.get("player"):
                        trace.append(
                            {
                                "tick": state["ticks"],
                                "y": float(Decimal(player["global_y"]) - base),
                                "origin": int(player["origin_y"]),
                                "vy": round(player["velocity"][1], 5),
                                "ground": player["on_ground"],
                                "hp": player["health"],
                                "riding": state.get("riding"),
                                "chunks": state["chunks"],
                            }
                        )
                    else:
                        raise AssertionError(f"Lost player while sampling {label}")
                    if not seated or trace[-1]["riding"] is not None:
                        remaining -= 1
                (out / (label + ".json")).write_text(json.dumps(trace, indent=1), encoding="utf8")
                return trace

            try:
                deadline = time.monotonic() + 480
                while not endpoint.exists():
                    if process.poll() is not None or time.monotonic() > deadline:
                        raise RuntimeError(f"Startup failed, see {home}")
                    time.sleep(0.2)
                call("wait-for", "loaded", "--timeout", "300", timeout=320)
                elapsed = time.perf_counter() - start
                status = call("status")
                record(
                    name,
                    startup_seconds=elapsed,
                    chunks=status.get("chunks"),
                    player=status.get("player"),
                    screen=status.get("screen"),
                )
                if other_dimension is not None:
                    assert other_dimension != "minecraft:overworld"
                    assert status["dimension"] == other_dimension, status["dimension"]
                if ordinary or other_dimension is not None:
                    assert "global_y" not in status["player"]
                else:
                    assert "global_y" in status["player"]
                yield call, process, sample
            finally:
                if process.poll() is None:
                    try:
                        if endpoint.exists():
                            call("quit", timeout=60)
                        process.wait(timeout=60)
                    except (RuntimeError, subprocess.TimeoutExpired):
                        if process.poll() is None:
                            process.terminate()
                            process.wait(timeout=30)
                        raise
                if process is interrupted:
                    endpoint.unlink(missing_ok=True)
                elif process.returncode:
                    raise RuntimeError(f"Game exited with {process.returncode}, see {home}")
                record(name + "-shutdown", exit_code=process.returncode)

    def settle(call, timeout=60, *, at_y=None, at_origin=None):
        limit = time.monotonic() + timeout
        previous, stable = -1, 0
        while True:
            status = call("status")
            chunks = status.get("chunks", 0)
            # The previous window's small overlap can be visible for one
            # packet turn with zero pending meshes, before the full stream.
            # A busy save can leave the previous frame fully meshed for
            # several seconds after the client has sent a teleport.
            ready = chunks and not status.get("pending_chunks", 0) and not status.get("terrain_loading")
            player = status.get("player") or {}
            y = player.get("global_y")
            if at_origin is not None:
                ready = ready and str(at_origin) == player.get("origin_y")
            if ready and (at_y is None or (y is not None and Decimal(y) == at_y)):
                stable = stable + 1 if chunks == previous else 0
                if stable >= 2:
                    return status
            else:
                stable = 0
            previous = chunks
            if time.monotonic() > limit:
                if at_origin is not None:
                    raise RuntimeError(f"Expected origin {at_origin}, last origin {player.get('origin_y')}")
                if at_y is not None:
                    raise RuntimeError(f"Travel did not settle at Y {at_y}, last Y {y}")
                raise RuntimeError(f"Streaming did not settle, {status.get('streaming')}")
            call("wait", 8)

    def capture(call, name):
        call("screenshot", out / (name + ".png"))
        if not (out / (name + ".png")).is_file():
            raise RuntimeError("Missing capture " + name)
        return out / (name + ".png")

    def measure(call, process, name):
        status = settle(call)

        def cpu_seconds():
            if os.name != "nt":
                return None
            import ctypes
            from ctypes import wintypes

            values = [ctypes.c_uint64() for _ in range(4)]
            if ctypes.windll.kernel32.GetProcessTimes(
                wintypes.HANDLE(int(process._handle)),
                *(ctypes.byref(v) for v in values),
            ):
                return (values[2].value + values[3].value) / 10_000_000
            return None

        cpu_start = cpu_seconds()
        start = time.perf_counter()
        bench = call("bench", args.seconds)
        elapsed = time.perf_counter() - start
        cpu_end = cpu_seconds()
        cpu_cores = (
            None if cpu_start is None or cpu_end is None else (cpu_end - cpu_start) / elapsed
        )
        rss = None
        if os.name == "nt":
            import ctypes
            from ctypes import wintypes

            class Memory(ctypes.Structure):
                _fields_ = [("cb", wintypes.DWORD), ("faults", wintypes.DWORD)] + [
                    (key, ctypes.c_size_t)
                    for key in ("peak", "resident", "a", "b", "c", "d", "e", "f")
                ]

            counters = Memory()
            counters.cb = ctypes.sizeof(counters)
            if ctypes.windll.psapi.GetProcessMemoryInfo(
                wintypes.HANDLE(int(process._handle)),
                ctypes.byref(counters),
                counters.cb,
            ):
                rss = counters.resident
        gpu = None
        if shutil.which("nvidia-smi"):
            smi = subprocess.run(
                [
                    "nvidia-smi",
                    "--query-gpu=memory.used,utilization.gpu",
                    "--format=csv,noheader,nounits",
                ],
                capture_output=True,
                check=False,
                text=True,
            )
            if smi.returncode == 0:
                gpu = smi.stdout.strip()
        record(
            name,
            chunks=status["chunks"],
            pending=status["pending_chunks"],
            rss_bytes=rss,
            cpu_cores=cpu_cores,
            system_gpu_mib_percent=gpu,
            stats=bench,
        )

    if args.mode in maxless_interactions.CHECKS:
        if args.mode in ("eyes", "progression", "biome-boundary") and args.seed != 671233:
            raise ValueError("The coordinates in this scenario require seed 671233")
        return maxless_interactions.CHECKS[args.mode](launch, settle, record, capture)
    if args.mode == "pillars":
        return check_pillars(launch, settle, record, game)
    if args.mode == "release":
        return check_release(launch, settle, record, game)
    if args.mode == "drop-travel":
        return check_drop_travel(launch, settle, record, capture)
    if args.mode == "vehicles":
        return check_vehicles(launch, settle, record, capture)
    if args.mode == "edges":
        if args.seed != 671233:
            raise ValueError("The known gate foundation in edges requires seed 671233")
        return check_edges(launch, settle, record, capture)
    if args.mode == "lodestone":
        return check_lodestone(launch, settle, capture, record)
    if args.mode in ("endpoints", "imports"):
        return maxless_endpoints.endpoints(
            launch, settle, capture, record, game, irregular=args.mode == "imports"
        )
    if args.mode in ("carry", "capacity"):
        return check_carry(launch, settle, capture, record, game, args.mode == "capacity")
    if args.mode == "facing":
        return check_facing(launch, settle, record)
    if args.mode == "construction":
        return check_construction(launch, settle, capture, record)
    if args.mode in ("revive-keep", "revive-drop"):
        return check_respawn_checkpoint(
            launch, settle, interrupt, record, args.mode == "revive-keep"
        )
    if args.mode in ("save-lock", "parked-save"):
        def observer(stage):
            endpoints = list(out.glob(stage + "-*/control.json"))
            assert len(endpoints) == 1
            endpoint = endpoints[0]
            return control(ctl, endpoint, game, game_env(endpoint.parent / "observer"))

        check = (maxless_save_cases.check_lock if args.mode == "save-lock"
                 else maxless_save_cases.check_parked)
        return check(game, observer, launch, settle, interrupt, record)
    if args.mode == "checkpoint":
        return check_checkpoint(launch, settle, interrupt, record)
    options = [] if ordinary else ["--maxless"]
    if args.mode == "motion":
        options.extend(["--maxless-spacing", "4096"])
    if args.mode == "bounded":
        options.extend(
            [
                "--maxless-floor",
                "-512",
                "--maxless-ceiling",
                "512",
                "--maxless-spacing",
                "512",
            ]
        )
    with launch("first", *options) as (call, process, sample):
        if args.mode in ("baseline", "vanilla"):
            call("command", "gamerule random_tick_speed 0")
        call("command", "time set noon")
        call("command", "weather clear")
        call("look", -38, 15)
        call("wait", 25)
        if args.mode == "bounded":
            check_limits(call, settle, capture, record)
            return
        if args.mode == "survival":
            check_survival(call, sample, settle, capture, record)
            return
        if args.mode == "stall":
            check_stall(call, sample, settle, record, game)
            return
        if args.mode in ("cruise", "expedition"):
            check_cruise(
                call,
                sample,
                settle,
                capture,
                record,
                measure,
                process,
                args.mode == "expedition",
            )
            return
        if args.mode == "motion":
            check_motion(call, sample, capture, record)
            return
        measure(call, process, "spawn")
        capture(call, "spawn")
        if args.mode != "maxless":
            check_standard(call, record)
            return
        call("command", "gamemode spectator")
        call("wait", 10)

        def teleport(y, name):
            start = time.perf_counter()
            call("command", "tp @s 0.5 " + str(y) + " 0.5")
            deadline = time.monotonic() + 60
            while True:
                call("wait", 3)
                player = call("status")["player"]
                if Decimal(player["global_y"]) == Decimal(y):
                    break
                if time.monotonic() >= deadline:
                    raise AssertionError((name, y, player, call("chat-log")))
            took = time.perf_counter() - start
            state = settle(call, at_y=Decimal(y))
            record(
                name,
                to=str(y),
                arrival_seconds=took,
                settled_seconds=time.perf_counter() - start,
                player=state["player"],
                chunks=state["chunks"],
            )
            return state["player"]

        def block(x, absolute_y, z, expected):
            origin = int(call("status")["player"]["origin_y"])
            local_y = absolute_y - origin
            assert -192 <= local_y < 448, (absolute_y, origin)
            for _ in range(10):
                got = call("block", x, local_y, z)
                if got["block"] == "minecraft:" + expected:
                    return got
                call("wait", 3)
            raise AssertionError((absolute_y, expected, got, call("messages", 6)))

        # This marker lies in the overlap, survives the return trip, then leaves
        # the resident window altogether. Query by local Y through the raw probe.
        first = teleport("210.25", "marker-site")
        assert first["origin_y"] == "0", first
        call("command", "setblock ~1 ~ ~ diamond_block")
        block(1, 210, 0, "diamond_block")
        teleport("224.25", "upper")
        block(1, 210, 0, "diamond_block")
        call("command", "setblock ~1 ~-14 ~ gold_block")
        block(1, 210, 0, "gold_block")
        teleport("31.75", "lower")
        teleport("210.25", "revisit")
        block(1, 210, 0, "gold_block")
        record("overlap-marker", block="gold_block")
        for y, name in [
            ("2147483648.25", "high"),
            ("-9223372036854775808.25", "deep"),
            ("18446744073709551616.125", "distant"),
        ]:
            teleport(y, name)
            measure(call, process, name + "-bench")
            capture(call, name)
        # Survival disables spectator flight so actual collision resolves the
        # fraction onto an edited floor at a coordinate too large for the wire.
        call("command", "fill ~-2 ~-1 ~-2 ~2 ~-1 ~2 smooth_stone")
        call("command", "fill ~-2 ~ ~-2 ~2 ~2 ~2 air")
        call("command", "setblock ~1 ~ ~ emerald_block")
        block(1, 2**64, 0, "emerald_block")
        call("command", "gamemode survival")
        call("wait", 25)
        grounded = call("status")["player"]
        assert abs(Decimal(grounded["global_y"]) - Decimal(2**64)) < Decimal("0.001"), grounded
        assert grounded["on_ground"], grounded
        record("collision", player=grounded)
        if args.gameplay:
            h = 2**64
            local = h - int(grounded["origin_y"])
            call("command", "give @s lapis_block 2")
            call("wait", 5)
            placed = call("place", -1, local, 0, "--item", "lapis_block")
            block(-1, h, 0, "lapis_block")
            call("command", "give @s diamond_pickaxe")
            call("wait", 5)
            call("select", "diamond_pickaxe")
            broken = call("break", -1, local, 0, "--timeout", 8)
            block(-1, h, 0, "air")
            assert placed["inventory_change"]["minecraft:lapis_block"] == -1, placed
            assert broken["drops"]["minecraft:lapis_block"] == 1, broken
            record("survival-place-break", placed=placed, broken=broken)

            # Exercise absolute command coordinates beyond u64. A lit lamp,
            # an inventory and a named marker entity survive independently.
            for command in (
                f"setblock -1 {h} 0 redstone_lamp",
                f"setblock -2 {h} 0 redstone_block",
                f"setblock 0 {h} 1 barrel",
                f"item replace block 0 {h} 1 container.0 with minecraft:diamond 7",
                'summon minecraft:armor_stand ~ ~ ~-1 {NoGravity:1b,Tags:["MaxlessStand"]}',
                "gamerule keep_inventory true",
                "spawnpoint @s ~ ~ ~",
            ):
                call("command", command)
            call("wait", 12)
            lamp = block(-1, h, 0, "redstone_lamp")
            assert "lit=true" in lamp["state"], lamp
            light = call("light", -1, local, 0, -1, local, 0)
            assert light["block"] == "f", light
            record("powered-before-save", lamp=lamp, light=light)
        call("command", "gamemode creative")
        call("look", -63, 44)
        call("wait", 6)
        call("key", "f3", "tap")
        call("wait", 4)
        capture(call, "debug")
        call("key", "f3", "tap")
        call("save")
    with launch("reopen") as (call, process, _sample):
        status = settle(call)
        assert Decimal(status["player"]["global_y"]) == Decimal(2**64), status["player"]
        block(1, 2**64, 0, "emerald_block")
        record("recovered", player=status["player"])
        if args.gameplay:
            h = 2**64
            local = h - int(status["player"]["origin_y"])
            lamp = block(-1, h, 0, "redstone_lamp")
            assert "lit=true" in lamp["state"], lamp
            call("command", "setblock ~-2 ~ ~ air")
            call("wait", 12)
            lamp = block(-1, h, 0, "redstone_lamp")
            light = call("light", -1, local, 0, -1, local, 0)
            assert "lit=false" in lamp["state"] and light["block"] == "0", (lamp, light)
            call(
                "command",
                "execute if entity @e[type=armor_stand,tag=MaxlessStand,distance=..6] run setblock ~1 ~ ~-1 copper_block",
            )
            block(1, h, -1, "copper_block")
            record("recovered-redstone-and-entity", lamp=lamp, light=light)
            call("interact", 0, local, 1)
            call("wait", 6)
            screen = call("screen")
            slots = [s for s in screen.get("slots", []) if s.get("slot") == 300]
            assert (
                slots and slots[0].get("item") == "minecraft:diamond" and slots[0].get("count") == 7
            ), slots
            capture(call, "restored-barrel")
            record("recovered-inventory", slot=slots[0])
            call("key", "esc", "tap")
            call("wait", 5)
            call("command", "gamemode spectator")
            teleport("84", "death-site")
            call("command", "fill -1 80 -1 1 80 1 stone")
            call("command", "fill -1 81 -1 1 85 1 air")
            block(0, 80, 0, "stone")
            call("command", "gamemode survival")
            call("wait", 30)
            away = settle(call)["player"]
            assert away["on_ground"] and Decimal(away["global_y"]) == 81, away
            assert away["recovery_target"] is None, away
            call("command", "kill @s")
            call("wait", 30)
            assert call("status")["screen"] == "dead"
            call("click", "respawn")
            call("wait", 30)
            respawned = settle(call)["player"]
            assert Decimal(respawned["global_y"]) == h and respawned["health"] > 0, respawned
            assert respawned["recovery_target"] is None, respawned
            record("global-respawn", player=respawned)

        def compass(player, label):
            expected = [0, 81 - int(player["origin_y"]), 0]
            assert player["recovery_target"] == expected, (label, expected, player)
            record(label, target=expected, origin=player["origin_y"])

        call("command", "gamemode spectator")
        call("wait", 8)
        home = teleport("210.25", "return-home")
        if args.gameplay:
            compass(home, "return-after-death")
        block(1, 210, 0, "gold_block")
        teleport("100", "center")
        start = teleport("222.5", "below-threshold")
        assert int(start["origin_y"]) == 0, start
        call("key", "space", "down")
        try:
            call("wait", 14)
        finally:
            call("key", "space", "up")
        call("wait", 15)
        shifted = settle(call)["player"]
        assert int(shifted["origin_y"]) == 128 and Decimal(shifted["global_y"]) > 224, shifted
        block(1, 210, 0, "gold_block")
        record("flight", player=shifted)
        if args.gameplay:
            compass(shifted, "compass-after-flight")
        call("command", "tp @s 0.5 161.5 0.5")
        call("wait", 20)
        call("key", "shift", "down")
        try:
            call("wait", 14)
        finally:
            call("key", "shift", "up")
        call("wait", 15)
        descended = settle(call)["player"]
        assert int(descended["origin_y"]) == 0 and Decimal(descended["global_y"]) < 160, descended
        block(1, 210, 0, "gold_block")
        record("descent", player=descended)
        if args.gameplay:
            compass(descended, "compass-after-descent")
            distant = teleport(h, "compass-out-of-view")
            assert distant["recovery_target"] is None, distant
            call("save")
    if args.gameplay:
        with launch("compass") as (call, process, _sample):
            player = settle(call)["player"]
            assert Decimal(player["global_y"]) == h and player["recovery_target"] is None, player
            call("command", "gamemode spectator")
            call("wait", 8)
            compass(teleport("100", "revisit-after-restart"), "compass-after-restart")
            block(0, 80, 0, "stone")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("bins", "resources", "out"):
        parser.add_argument("--" + flag, type=Path, required=True)
    parser.add_argument(
        "--full-hd", action="store_true", help="render 1920 by 1080 instead of 1280 by 720"
    )
    parser.add_argument(
        "--mode",
        choices=[
            "baseline",
            "vanilla",
            "maxless",
            "motion",
            "bounded",
            "cruise",
            "expedition",
            "checkpoint",
            "save-lock",
            "parked-save",
            "revive-keep",
            "revive-drop",
            "stall",
            "survival",
            "construction",
            "release",
            "edges",
            "vehicles",
            "drop-travel",
            "lodestone",
            "carry",
            "capacity",
            "endpoints",
            "imports",
            "pillars",
            *maxless_interactions.CHECKS,
            "facing",
        ],
        help="checkpoint, save-lock, parked-save and revive modes stop their own test games abruptly",
        required=True,
    )
    parser.add_argument("--seed", type=int, default=671233)
    parser.add_argument("--distance", type=int, default=5)
    parser.add_argument("--seconds", type=int, default=8)
    parser.add_argument(
        "--gameplay",
        action="store_true",
        help="test survival edits, redstone, a container, an entity and respawn across restart",
    )
    if not __debug__:
        parser.error("run without -O to enable assertions")
    run(parser.parse_args())


if __name__ == "__main__":
    main()
