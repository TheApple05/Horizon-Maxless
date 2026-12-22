"""Native Maxless interaction scenarios run by maxless_e2e.py."""

import itertools
import math
import time
from decimal import Decimal


def waterfall(launch, settle, record, capture):
    def cmd(text, n=8):
        call("command", text)
        call("wait", n)

    def column(phase):
        m = settle(call)["player"]
        origin = int(m["origin_y"])
        blocks = {
            str(y): call("block", 0, y - origin, 0)["block"]
            for y in range(841, max(820, origin - 193), -1)
        }
        record(phase, origin=origin, blocks=blocks)
        return blocks

    with launch("start", "--maxless", "--maxless-spacing", "4096") as (call, _, _):
        cmd("gamemode spectator")
        # Isolate the entering scheduled flow from random ice formation.
        cmd("gamerule random_tick_speed 0")
        cmd("tp @s 4.5 1130 -5.5", 27)
        assert settle(call)["player"]["origin_y"] == "1024"
        cmd("fill -1 832 -1 1 842 1 glass")
        cmd("fill 0 832 0 0 842 0 air")
        cmd("setblock 0 841 0 water", 150)
        assert column("at-edge")["832"] == "minecraft:water"
        call("save")
        cmd("tp @s 4.5 1040 -5.5", 135)
        assert settle(call)["player"]["origin_y"] == "896"
        assert column("entered")["825"] == "minecraft:water", "flow stopped at the seam"
        call("save")
    with launch("restart") as (call, _, _):
        call("wait", 28)
        assert column("after-restart")["825"] == "minecraft:water", "flow lost on restart"


def eyes(launch, settle, record, capture):
    def command(line, ticks=7):
        call("command", line)
        call("wait", ticks)

    def last():
        return call("chat-log", 1)["chat"][0]

    with launch("flight", "--maxless", "--maxless-spacing", "512") as (call, _, _):
        command("time set noon")
        command("weather clear")
        command("difficulty peaceful")
        command("gamemode spectator")
        command("effect give @s minecraft:night_vision 600 0 true")
        for index, (px, pz, y) in enumerate(
            [(0.5, 0.5, 114), (440.0, -424.0, 2**207 + 110), (440.0, -424.0, -(2**207) + 110)]
        ):
            command(f"tp @s {px} {y} {pz} -134 0", 25)
            origin = int(settle(call)["player"]["origin_y"])
            command("locate structure minecraft:stronghold")
            report = last()
            record("locate", x=px, y=str(y), z=pz, message=report)
            assert "440, 11, -420" in report, report
            # A test floor for a real Survival throw. The first flight
            # must point toward positive X and negative Z.
            command("fill ~-2 ~ ~-2 ~2 ~4 ~2 air")
            command("fill ~-2 ~-1 ~-2 ~2 ~-1 ~2 smooth_stone")
            command("gamemode survival", 10)
            command("item replace entity @s weapon.mainhand with ender_eye 3")
            call("look", -134, -16)
            call("wait", 6)
            call("mouse", "right", "click")
            call("wait", 12)
            client = call("status")
            held = client.get("held")

            def find(state):
                matches = [p for p in state["projectiles"] if p["kind"] == "minecraft:eye_of_ender"]
                assert len(matches) == 1, matches
                at = matches[0]["position"]
                assert all(map(math.isfinite, at)), at
                return at

            start = find(call("simulation"))
            shown = find(client)
            call("wait", 14)
            finish = find(call("simulation"))
            record(
                "throw",
                step=index,
                origin=str(origin),
                held=held,
                shown=shown,
                start=start,
                finish=finish,
            )
            assert held and held.get("count") == 2, held
            if index == 0:
                assert finish[0] > start[0] > px and finish[2] < start[2] < pz, finish
            else:
                assert finish[0] == px and finish[2] == pz, finish
                assert finish[1] < start[1] if index == 1 else finish[1] > start[1], finish
            call("wait", 80)
            command("gamemode spectator")
        command("tp @s 440.5 11 -419.5 180 5", 28)
        position = settle(call)["player"]
        assert Decimal(position["global_y"]) == 11
        block = call("block", 440, 10 - int(position["origin_y"]), -420)
        assert block["block"].endswith("bricks"), block
        capture(call, "entrance")
        call("save")


def biomes(launch, settle, record, capture):
    def cmd(text, ticks=7):
        call("command", text)
        call("wait", ticks)

    with launch("search", "--maxless") as (call, _, _sample):
        cmd("gamemode spectator")
        failures = []
        for n in (2**64 + 85, -(2**207) + 85, 10**180 + 85):
            cmd(f"tp @s 0.5 {n} 0.5", 20)
            assert Decimal(settle(call)["player"]["global_y"]) == n
            cmd("fillbiome ~-4 ~-4 ~-4 ~4 ~4 ~4 minecraft:mushroom_fields", 20)
            cmd("execute if biome ~ ~ ~ minecraft:mushroom_fields run say matching-biome")
            msg = call("chat-log", 3)["chat"]
            if len(str(n)) <= 68:
                assert f"-4, {n - 5}, -4 and 4, {n + 3}, 4" in msg[1], msg
            else:
                assert msg[1].count("...[") == 2 and len(msg[1]) < 175, msg
            cmd("locate biome minecraft:mushroom_fields", 9)
            line = call("chat-log", 1)["chat"][0]
            record("located", y=str(n), confirmed=msg, line=line)
            ok = (
                "matching-biome" in " ".join(msg)
                and "mushroom_fields" in line
                and ("0 blocks" in line or "0 block" in line)
            )
            ok = ok and (
                (str(n) in line) if len(str(n)) <= 68 else ("...[" in line and len(line) < 150)
            )
            if not ok:
                failures.append(str(n))
            if n < 0:
                cmd("waypoint modify @s color red")
                cmd("waypoint list")
                waypoints = call("chat-log", 2)["chat"]
                record("waypoints", lines=waypoints)
                assert "MaxlessTest" in waypoints[0] and "overworld" in waypoints[0], waypoints
                capture(call, "locate-deep")
        assert not failures, failures


def biome_boundary(launch, settle, record, capture):
    """A sharp biome border must stay attached to the same blocks when the window moves."""

    def cmd(text, ticks=7):
        call("command", text)
        call("wait", ticks)

    def sample(base, foot):
        cmd(f"tp @s 0.5 {base + foot} 0.5", 20)
        player = settle(call, at_y=base + foot)["player"]
        assert Decimal(player["global_y"]) == base + foot
        origin = int(player["origin_y"])
        for name in ("plains", "mushroom_fields"):
            cmd(f"execute if biome 0 {base + 80} 2 minecraft:{name} run say result-{name}")
        msg = call("chat-log", 2)["chat"]
        return (origin - base, msg)

    # At seed 671233, (0, 80, 2) picks quart (0, 20, 0). If the jitter
    # mixes the shifted local Y it picks (-1, 20, 0) after a 128-block move.
    with launch("border", "--maxless") as (call, _, _sample):
        cmd("gamemode spectator")
        problems = []
        for base in (0, 1 << 207, -(1 << 207)):
            cmd(f"tp @s 0.5 {base + 80} 0.5", 24)
            settle(call, at_y=base + 80)
            cmd(f"fillbiome -8 {base + 72} -8 -1 {base + 87} 7 minecraft:plains", 17)
            cmd(f"fillbiome 0 {base + 72} -8 7 {base + 87} 7 minecraft:mushroom_fields", 17)
            records = [sample(base, y) for y in (80, 224, 80)]
            record("border", y=str(base + 80), visits=records)
            if [pair[0] for pair in records] != [0, 128, 0] or not all(
                "result-mushroom_fields" in msg[0] for _, msg in records
            ):
                problems.append((str(base), records))
        assert not problems, problems


def frame(launch, settle, record, capture):
    def cmd(line, ticks=8):
        call("command", line)
        call("wait", ticks)

    def where(y, angle=0):
        cmd(f"tp @s 0.5 {y} 0.5 0 {angle}", 23)
        p = settle(call, at_y=y)["player"]
        assert Decimal(p["global_y"]) == y
        return int(p["origin_y"])

    def use(item):
        cmd(f"item replace entity @s weapon.mainhand with minecraft:{item}")
        call("look", 0, -90)
        call("wait", 6)
        call("mouse", "right", "click")
        call("wait", 14)

    def gem(stage):
        cmd("data get entity @e[type=minecraft:item_frame,limit=1] Item.id")
        text = call("chat-log", 1)["chat"][0]
        record(stage, frame=text, origin=call("status")["player"]["origin_y"])
        return "diamond" in text

    with launch("attach", "--maxless", "--maxless-spacing", "4096") as (call, _, _):
        cmd("gamemode spectator")
        assert where(445) == 256
        cmd("fill -2 444 -2 2 444 2 smooth_stone")
        cmd("fill -2 445 -2 2 452 2 air")
        cmd("setblock 0 448 0 emerald_block")
        cmd("gamemode survival")
        use("item_frame")
        use("diamond")
        if not gem("set"):
            record("debug", chat=call("chat-log", 8)["chat"], state=call("status")["player"])
            raise AssertionError("could not set up the frame")
        cmd("gamemode spectator")
        where(445, -90)
        capture(call, "before")
        call("save")
        assert where(128) == 0
        call("wait", 143)
        edge = gem("support-above")
        call("save")
    with launch("restart") as (call, _, _):
        call("wait", 111)
        held = gem("after-restart")
        assert where(445, -90) == 256
        call("wait", 112)
        capture(call, "after")
        final = gem("after-return")
        assert edge and held and final, "frame lost when attached to unloaded block"
        cmd("setblock 0 448 0 air", 125)
        assert not gem("legitimate-break")
        cmd("data get entity @e[type=item,limit=1] Pos")
        assert "entity data" in call("chat-log", 1)["chat"][0]
        call("save")


def progression(launch, settle, record, capture):
    """Use untouched Overworld terrain and native controls to collect lava and complete a ring."""

    def cmd(line, n=8):
        call("command", line)
        call("wait", n)

    def move(x, y, z, yaw=0, pitch=0):
        cmd(f"tp @s {x} {y} {z} {yaw} {pitch}", 19)
        state = settle(call)["player"]
        assert abs(Decimal(state["global_y"]) - y) < Decimal("0.002"), state
        return int(state["origin_y"])

    def aim(yaw, pitch):
        call("look", yaw, pitch)
        call("wait", 5)

    def click():
        call("mouse", "right", "click")
        call("wait", 12)
        return call("status").get("held") or {}

    def scene(phase):
        call("key", "f1", "tap")
        call("wait", 4)
        capture(call, phase)
        call("key", "f1", "tap")

    def view(x, y, z, dx, dy, dz):
        ox = int(call("status")["player"]["origin_y"])
        return call("blocks", x, y - ox, z, x + dx, y + dy - ox, z + dz)["counts"]

    with launch("source", "--maxless", "--maxless-spacing", "512") as (call, _, _sample):
        cmd("difficulty peaceful")
        cmd("weather clear")
        cmd("time set 1000")
        cmd("gamemode spectator")
        cmd("effect give @s minecraft:night_vision 1200 0 true")
        # The natural spring and ring are untouched. Commands move the camera
        # and provide tools only. Use actual Survival interactions for both.
        x, y, z = 88, 68, 184
        origin = move(x + 2, y + 6, z + 4.5, 159.44, 57.65)
        call("wait", 25)
        spring = view(x - 4, y, z - 3, 8, 0, 6)
        record("spring", source=[x, y, z], blocks=spring)
        assert spring.get("minecraft:lava", 0) >= 10, spring
        scene("lava")

        def bank(dz):
            return next(
                t + 1
                for t in range(y + 4, y - 1, -1)
                if call("block", x, t - origin, z + dz)["block"]
                not in ("minecraft:lava", "minecraft:air")
            )

        rim = bank(2)
        shore = bank(3)
        angle = math.degrees(math.atan2(rim + 1.62 - y - 0.86, 2))
        record("shore", ground=shore, rim=rim, angle=angle)
        move(x + 0.5, rim, z + 2.5, 180, angle)
        cmd("gamemode survival", 14)
        cmd("item replace entity @s weapon.mainhand with bucket")
        aim(180, angle)
        held = click()
        after = view(x - 4, y, z - 3, 8, 0, 6)
        record("bucket", held=held, after=after, player=call("status")["player"])
        assert held.get("item") == "minecraft:lava_bucket", held
        assert after.get("minecraft:lava", 0) >= 10
        # Empty a water bucket against the edge to cast obsidian.
        angle = math.degrees(math.atan2(shore + 1.62 - rim, 1))
        move(x + 0.5, shore, z + 3.5, 180, angle)
        cmd("item replace entity @s weapon.mainhand with water_bucket")
        aim(180, angle)
        held = click()
        call("wait", 91)
        cooled = view(x - 4, y, z - 3, 8, 0, 6)
        record("cast", blocks=cooled, held=held)
        assert held.get("item") == "minecraft:bucket" and cooled.get("minecraft:obsidian", 0) >= 10
        # Stay on the dry bank. Standing in the source pushes the
        # player into the pool and out of reach of the pickup point.
        aim(180, math.degrees(math.atan2(shore + 1.62 - rim - 0.88, 1)))
        collected = click()
        assert collected.get("item") == "minecraft:water_bucket", collected
        call("wait", 91)
        drained = view(x - 4, y, z - 3, 8, 2, 6)
        record("drained", blocks=drained, held=collected)
        assert "minecraft:water" not in drained and drained["minecraft:obsidian"] >= 10, drained
        cmd("gamemode spectator")
        move(x + 2, y + 6, z + 4.5, 159.44, 57.65)
        scene("obsidian")
        cx, cy, cz = 440, 12, -424
        move(cx + 0.5, cy + 1, cz + 4.5, 180, 29)
        initial = view(cx - 2, cy, cz - 2, 4, 0, 4)
        record("ring", blocks=initial)
        assert initial.get("minecraft:end_portal_frame") == 12, initial
        assert initial.get("minecraft:end_portal", 0) == 0
        assert view(cx - 1, cy - 2, cz - 1, 2, 0, 2).get("minecraft:lava") == 9
        scene("vault")
        sides = [(0, 1, 180), (1, 0, 90), (0, -1, 0), (-1, 0, -90)]
        cmd("item replace entity @s weapon.mainhand with ender_eye 12")
        for i, (nx, nz, yaw) in enumerate(sides):
            for j, u in enumerate([-1, 0, 1]):
                start = [cx + 0.5 + 4 * nx + u * nz, cy - 1, cz + 0.5 + 4 * nz + u * nx]
                move(*start, yaw, 7)
                if i == 0 and j == 0:
                    cmd("gamemode survival")
                aim(yaw, 7)
                state = call("status")
                assert state["player"]["on_ground"], state["player"]
                remaining = 11 - (3 * i + j)
                held = click()
                v = view(cx - 2, cy, cz - 2, 4, 0, 4)
                record("insert", side=i, slot=j, remaining=held.get("count", 0), ring=v)
                assert held.get("count", 0) == remaining, (held, start)
                assert v.get("minecraft:end_portal", 0) == (0 if remaining else 9)
        cmd("gamemode spectator")
        move(cx + 0.5, cy + 1, cz + 4.5, 180, 29)
        scene("activated")
        call("save")
    with launch("reopen") as (call, _, _sample):
        now = view(cx - 2, cy, cz - 2, 4, 0, 4)
        assert now.get("minecraft:end_portal") == 9 and now.get("minecraft:end_portal_frame") == 12
        record("restored", blocks=now)
        cmd("gamemode survival")
        cmd(f"tp @s {cx + 0.5} {cy + 1} {cz + 0.5}", 20)
        for _ in range(25):
            state = call("status")
            if (
                state.get("dimension") == "minecraft:the_end"
                and state.get("chunks", 0) > 0
                and not state.get("terrain_loading")
            ):
                break
            call("wait", 10)
        record(
            "arrival",
            dimension=state.get("dimension"),
            chunks=state.get("chunks"),
            screen=state.get("screen"),
            position=state["player"]["position"],
        )
        assert state["dimension"] == "minecraft:the_end"
        call("wait", 30)
        capture(call, "arrival")
        call("save")


def return_command(launch, settle, record, capture):
    def cmd(line, ticks=8):
        call("command", line)
        call("wait", ticks)

    def at(stage, dim):
        dest = "minecraft:" + dim
        for _ in range(10):
            state = call("status")
            if (
                state.get("dimension") == dest
                and state.get("screen") == "playing"
                and state["chunks"] > 0
                and not state.get("terrain_loading")
            ):
                break
            call("wait", 6)
        state = call("status")
        p = state["player"]
        record(
            stage,
            dimension=state["dimension"],
            origin=p.get("origin_y"),
            y=p.get("global_y"),
            position=p["position"],
            chat=call("chat-log", 2)["chat"],
        )
        assert state["dimension"] == dest, stage
        return p

    def route(dim, xyz):
        cmd("execute in minecraft:" + dim + " run tp @s " + xyz, 37)

    with launch("tour", "--maxless") as (call, _, _):
        cmd("gamemode spectator")
        cmd("effect give @s minecraft:night_vision 900 0 true")
        destinations = [(1 << 207) + 121, -(1 << 207) + 125]
        for idx, (other, goal) in enumerate(zip(["the_nether", "the_end"], destinations)):
            route(other, "0.5 94 0.5 12 3")
            at("depart-" + other, other)
            route("overworld", f"2.5 {goal}.125 1.5 38 15")
            p = at("return-" + other, "overworld")
            assert Decimal(p["global_y"]) == Decimal(f"{goal}.125")
            assert p["position"][0] == 2.5 and p["position"][2] == 1.5
            cmd(f"setblock ~ ~-1 ~ {'iron_block' if idx else 'gold_block'}")
            call("save")
    with launch("verify") as (call, _, _):
        for idx, goal in enumerate(destinations):
            route("overworld", f"2.5 {goal}.125 1.5 38 15")
            p = at(f"read-{idx}", "overworld")
            assert Decimal(p["global_y"]) == Decimal(f"{goal}.125")
            local = math.floor(Decimal(p["global_y"])) - int(p["origin_y"]) - 1
            assert call("block", 2, local, 1)["block"] == (
                "minecraft:iron_block" if idx else "minecraft:gold_block"
            )


def boosts(launch, settle, record, capture):
    """Compare a control flight and two Survival rockets that cross a window in mid-boost."""

    def command(line, ticks=5):
        call("command", line)
        call("wait", ticks)

    def rockets(state):
        return [p for p in state["projectiles"] if p["kind"] == "minecraft:firework_rocket"]

    with launch("rocket", "--maxless", "--maxless-spacing", "4096") as (call, _, sample):
        command("time set 1000")
        command("weather clear")
        command("difficulty peaceful")
        command("effect give @s minecraft:resistance 240 4 true")
        command("gamemode spectator")
        command("item replace entity @s armor.chest with minecraft:elytra")
        trials = [("control", 0, 131, 1), ("ascent", 2**207, 219, 1), ("dive", -(2**207), 52, -1)]
        failed = []
        for name, base, start, direction in trials:
            command(f"tp @s 0.5 {base + 113} 0.5 0 0", 18)
            assert int(settle(call)["player"]["origin_y"]) == base
            # Clear a three-block-wide vertical flight path at each location.
            for lo in (-110, 110):
                command(f"fill -1 {base + lo} -1 1 {base + lo + 219} 31 air")
            command(f"tp @s 0.5 {base + start} 0.5 0 0", 12)
            assert int(settle(call)["player"]["origin_y"]) == base
            command(
                "item replace entity @s weapon.mainhand with minecraft:firework_rocket[minecraft:fireworks={flight_duration:3,explosions:[]}] 3"
            )
            command("gamemode survival", 4)
            call("key", "space", "down")
            call("wait", 1)
            call("key", "space", "up")
            call("wait", 3)
            call("look", 0, -79 * direction)
            call("wait", 2)
            call("mouse", "right", "click")
            call("wait", 4)
            before = call("status")
            assert before["held"]["count"] == 2 and len(rockets(before)) == 1, before.get("held")
            trace = sample(name, 10, base)
            client = call("status")
            # A slow frame open can last longer than the initial ten samples.
            # The replacement rocket can arrive after its owner's position.
            if name != "control" and int(client["player"]["origin_y"]) == base:
                limit = time.monotonic() + 30
                while int(client["player"]["origin_y"]) == base:
                    assert time.monotonic() < limit, f"{name}: no frame change"
                    call("wait", 1)
                    client = call("status")
                call("wait", 3)
                client = call("status")
            # Compare live positions at the same instant to within two ticks.
            # Retake an unsynchronised pair based only on its timestamps.
            for _ in range(5):
                server = rockets(call("simulation"))
                after = call("status")
                span = after["ticks"] - client["ticks"]
                if span <= 2:
                    break
                client = after
            else:
                raise AssertionError(f"{name}: no simultaneous rocket observations")
            player = client["player"]
            local = rockets(client)
            offset = int(player["origin_y"]) - base
            vy = player["velocity"][1]
            record(
                name,
                position=player["position"],
                y=player["global_y"],
                offset=offset,
                vy=vy,
                clients=local,
                authoritative=server,
                ticks=client["ticks"] - before["ticks"],
                sample_ticks=span,
                speeds=[v["vy"] for v in trace],
            )
            if (
                offset != (0 if name == "control" else direction * 128)
                or direction * vy < 1.30
                or len(local) != 1
                or len(server) != 1
                or math.dist(local[0]["position"], player["position"]) > 5.0
                or math.dist(server[0]["position"], player["position"]) > 6.0
            ):
                failed.append(name)
            call("wait", 55)
            assert not rockets(call("simulation")), "expired boost came back"
            command("gamemode spectator")
        call("save")
        assert not failed, failed


def dive(launch, settle, record, capture):
    """A continuous steep dive keeps accumulating through a shift until the pilot pulls up."""

    def command(line, ticks=4):
        call("command", line)
        call("wait", ticks)

    def distance():
        command("data get entity @s fall_distance", 3)
        message = call("chat-log", 1)["chat"][0]
        return float(message.rsplit(" ", 1)[-1].removesuffix("d"))

    base = (1 << 207) + 2048
    with launch("dive", "--maxless", "--maxless-spacing", "4096") as (call, _, _):
        command("difficulty peaceful")
        command("gamemode spectator")
        command("effect give @s minecraft:resistance 240 4 true")
        command("item replace entity @s armor.chest with minecraft:elytra")
        command(f"tp @s 0.5 {base + 145} 0.5 0 0", 24)
        assert int(settle(call)["player"]["origin_y"]) == base
        command("gamemode survival")
        call("key", "space", "down")
        call("wait", 1)
        call("key", "space", "up")
        call("wait", 3)
        call("look", 0, 88)
        command("data get entity @s FallFlying", 3)
        assert call("chat-log", 1)["chat"][0].endswith(" 1b")
        samples = []
        for _ in range(25):
            fall = distance()
            p = call("status")["player"]
            y = float(Decimal(p["global_y"]) - base)
            samples.append((y, int(p["origin_y"]) - base, p["velocity"][1], fall))
            if y < -35:
                break
        call("look", 0, -40)
        climb = []
        for _ in range(10):
            call("wait", 4)
            recovered = distance()
            p = call("status")["player"]
            climb.append((p["velocity"][1], recovered, p["on_ground"]))
            if recovered < 4 and p["velocity"][1] > -0.5:
                break
        record("pull-up", flight=samples, climb=climb, recovered=recovered)
        assert climb[-1][0] > -0.5 and not any(row[2] for row in climb), climb
        assert samples[0][1] == 0 and samples[-1][1] == -128, samples
        assert all(row[2] < -0.5 for row in samples), samples
        assert all(a[3] <= b[3] for a, b in itertools.pairwise(samples)), samples
        assert samples[-1][3] > 125 and recovered < 4, (samples[-1], recovered)


def far_terrain(launch, settle, record, capture):
    def cmd(text, ticks=8):
        call("command", text)
        call("wait", ticks)

    def detail(phase):
        s = call("status")
        style = s["lod"]
        record(
            phase,
            lod=style,
            origin=s["player"]["origin_y"],
            y=s["player"]["global_y"],
            chunks=s["chunks"],
        )
        return style

    def wait(phase):
        st = time.monotonic()
        for i in range(110):
            call("wait", 12)
            s = call("status")["lod"]
            if s["source"] == "none" and i >= 3:
                break
            if (
                s["resident_quads"] > 0
                and s["sampled_target_tiles"] >= s["target_tiles"]
                and i >= 4
            ):
                break
            if time.monotonic() - st > 85:
                break
        record(phase + "-time", seconds=round(time.monotonic() - st, 3))
        lod = detail(phase)
        assert lod["source"] == "integrated" and lod["terrain_distance"] == 32, lod
        assert lod["active_tiles"] and lod["resident_quads"] and lod["target_tiles"], lod
        assert lod["sampled_target_tiles"] >= lod["target_tiles"], lod
        capture(call, phase)

    with launch("lod", "--maxless", "--maxless-spacing", "512") as (call, _, _):
        cmd("gamemode spectator")
        cmd("weather clear")
        cmd("time set 4000")
        cmd("gamerule advance_time false")
        call("key", "f1", "tap")
        call("lod-distance", 0)
        views = [
            ("inlet", "5.1 114 -25.3 -55.6 19"),
            ("islands", "102 797.4 316 107.2 29"),
            (
                "distant",
                "-393.5 205688069665150755269371147819668813122841983204197482918576398.125 -338.5 117 16",
            ),
            ("coast", "5.1 114 -25.3 -55.6 19"),
        ]
        for i, (name, xyz) in enumerate(views):
            cmd("tp @s " + xyz, 24)
            row = settle(call, at_y=Decimal(xyz.split()[1]))
            assert Decimal(row["player"]["global_y"]) == Decimal(xyz.split()[1]), row["player"]
            if i == 0:
                detail("near")
                capture(call, "near")
                call("lod-distance", 32)
            wait(name)
        call("lod-distance", 0)
        call("wait", 25)
        off = detail("off")
        assert off["source"] == "none" and not off["resident_quads"]
        capture(call, "off")
        call("save")


def far_flight(launch, settle, record, capture):
    """Walk a real camera across the seam and retire the temporary far view."""

    crossed = None

    def check_range(lod):
        # A retained buffer can be completely hidden by the near fog and
        # clip planes during the gap between the old and new samplers.
        if "presentable_quads" in lod:
            assert lod["presentable_quads"] > 0, lod
        if lod.get("carried_quads"):
            assert lod["terrain_distance"] >= lod["effective_distance"], lod

    def settled(label):
        nonlocal crossed
        samples = []
        deadline = time.monotonic() + 95
        while time.monotonic() < deadline:
            call("wait", 2 if crossed is not None else 10)
            state = call("status")
            lod = state["lod"]
            outer = lod.get("vertical")
            if crossed is not None:
                check_range(lod)
                samples.append({
                    "seconds": round(time.monotonic() - crossed, 4),
                    "y": state["player"].get("global_y"),
                    "resident": lod.get("resident_quads", 0),
                    "drawable": lod.get("presentable_quads"),
                    "published": lod.get("published_regions", 0),
                    "carried": lod.get("carried_quads", 0),
                    "range": lod["terrain_distance"],
                    "sampled": lod.get("sampled_target_tiles", 0),
                    "total": lod.get("target_tiles", 0),
                    "outside": (outer or {}).get("ready", 0),
                    "outside_total": (outer or {}).get("target", 0),
                })
            if (
                outer
                and outer["ready"] == outer["target"]
                and not outer["failed"]
                and not lod.get("has_reserve")
                and not lod.get("pending_upload")
                and not lod.get("carried_quads")
                and lod.get("presentable_quads", lod["resident_quads"])
                and lod["sampled_target_tiles"] == lod["target_tiles"]
                and lod["target_tiles"]
            ):
                call("wait", 18)
                state = call("status")
                record(label, stats=state["lod"], origin=state["player"]["origin_y"],
                       y=state["player"].get("global_y"), samples=samples)
                crossed = None
                return state
        raise RuntimeError(f"Scene took too long to settle at {label}")

    def cross(label, button, dy, *, reverse=False):
        nonlocal crossed
        before = call("status") if reverse else settled(label + "-ready")
        prior = int(before["player"]["origin_y"])
        if not reverse:
            capture(call, label + "-before")
        start = time.monotonic()
        motion = []
        call("key", button, "down")
        try:
            for _ in range(85 if reverse else 40):
                call("wait", 2)
                after = call("status")
                lod = after["lod"]
                check_range(lod)
                motion.append({
                    "seconds": round(time.monotonic() - start, 4),
                    "tick": after["ticks"],
                    "y": after["player"].get("global_y"),
                    "resident": lod.get("resident_quads", 0),
                    "drawable": lod.get("presentable_quads"),
                    "published": lod.get("published_regions", 0),
                    "carried": lod.get("carried_quads", 0),
                    "range": lod["terrain_distance"],
                })
                if prior != int(after["player"]["origin_y"]):
                    crossed = time.monotonic()
                    break
            else:
                raise AssertionError("Did not cross a window")
        finally:
            call("key", button, "up")
        lod = after["lod"]
        record(label, stats=lod, origin=after["player"]["origin_y"], motion=motion)
        assert int(after["player"]["origin_y"]) == prior + dy
        # Reuse can finish before the first poll. A nonempty covering view
        # must remain present at every sample, including a quick reversal.
        assert all(s["resident"] or s["carried"] for s in motion), motion
        if lod.get("carried_quads"):
            assert 0 < lod["carried_vertex_bytes"] <= 128 * 1024 * 1024
        capture(call, label + "-during")

    with launch("flight", "--maxless", "--maxless-spacing", "512") as (call, _, _):
        for cmd in [
            "gamemode spectator",
            "weather clear",
            "time set 4700",
            "gamerule advance_time false",
        ]:
            call("command", cmd)
            call("wait", 7)
        call("key", "f1", "tap")
        call("command", "tp @s 0.5 217.5 0.5 -24 23")
        call("wait", 24)
        assert settle(call)["player"]["origin_y"] == "0"
        call("lod-distance", 32)
        cross("ascent", "space", 128)
        settled("replacement")
        capture(call, "ascent-after")
        call("command", "tp @s 0.5 165.5 0.5 -24 23")
        call("wait", 24)
        assert settle(call)["player"]["origin_y"] == "128"
        cross("descent", "shift", -128)
        settled("returned")
        capture(call, "descent-after")
        call("command", "tp @s 0.5 217.5 0.5 -24 23")
        call("wait", 24)
        assert settle(call)["player"]["origin_y"] == "0"
        cross("reverse-up", "space", 128)
        cross("reverse-down", "shift", -128, reverse=True)
        settled("reverse-returned")
        capture(call, "reverse-after")
        call("command", "tp @s 0.5 4217.5 0.5 -24 23")
        call("wait", 15)
        jumped = call("status")
        assert int(jumped["player"]["origin_y"]) >= 3968
        assert not jumped["lod"].get("carried_quads")
        record("jump", stats=jumped["lod"])
        call("command", "tp @s 0.5 100 0.5 -24 23")
        call("wait", 25)
        assert settle(call)["player"]["origin_y"] == "0"
        call("command", "tp @s 0.5 217.5 0.5 -24 23")
        call("wait", 30)
        settle(call)
        cross("before-share", "space", 128)
        assert 0 < call("lan", "open", 0, "commands")["port"] < 65536
        call("wait", 12)
        shared = call("status")["lod"]
        assert not shared.get("carried_quads") and "vertical" in shared
        record("published", stats=shared)
        call("lod-distance", 0)
        call("wait", 20)
        off = call("status")["lod"]
        assert not off["resident_quads"] and not off.get("carried_quads")
        record("off", stats=off)


def vertical_view(launch, settle, record, capture):
    """Find and remove a saved platform visible only across an inactive window."""
    from PIL import Image

    base = (1 << 207) + 2048

    def cmd(line, ticks=7):
        call("command", line)
        call("wait", ticks)

    def photo(name, y, pitch, *, visible=False, outer=True):
        cmd(f"tp @s 0.5 {y} 0.5 0 {pitch}", 20)
        p = settle(call, at_y=y)["player"]
        assert Decimal(p["global_y"]) == y
        origin = int(p["origin_y"])
        t = time.monotonic()
        while True:
            call("wait", 10)
            lod = call("status")["lod"]
            v = lod.get("vertical")
            if not lod["distance"] or (
                lod["target_tiles"] > 0
                and lod["sampled_target_tiles"] >= lod["target_tiles"]
                and (not outer or (v and v["target"] and v["ready"] == v["target"]))
            ):
                break
            if time.monotonic() - t > 110:
                raise RuntimeError(lod)
        call("wait", 26)
        lod = call("status")["lod"]
        v = lod.get("vertical")
        with Image.open(capture(call, name)) as im:
            colors = im.convert("RGB").getcolors(maxcolors=im.width * im.height)
            red = sum(n for n, (r, g, b) in colors if r > g + 17 and r > b + 3)
            green = sum(n for n, (r, g, b) in colors if g > r + 44 and g > b + 15)
        record(
            name,
            origin=p["origin_y"],
            local_min=origin - base - 192,
            local_top=origin - base + 448,
            y=p["global_y"],
            red=red,
            green=green,
            elapsed=round(time.monotonic() - t, 3),
            stats=lod,
        )
        if outer:
            assert v and v["ready"] == v["target"] and 0 < v["target"] <= 502
            assert not v["pending"] and not v["failed"]
        else:
            assert v is None or v["resident_quads"] == 0
        if name in ("above", "below", "returned", "published", "removed"):
            assert origin - base - 192 > 2 or origin - base + 448 <= 0
        if name == "mainland":
            assert v["resident_quads"] > 0
        elif visible:
            assert red > 90 and green > 20, (name, red, green)
        else:
            assert red < 10 and green < 10, (name, red, green)

    with launch("vertical", "--maxless", "--maxless-spacing", "4096") as (call, _, _):
        for line in [
            "gamemode spectator",
            "time set 4700",
            "gamerule advance_time false",
            "weather clear",
            "effect give @s night_vision 1000 0 true",
        ]:
            cmd(line)
        call("key", "f1", "tap")
        call("lod-distance", 0)
        cmd(f"tp @s 0.5 {base + 48} 0.5 0 90", 35)
        local = base - int(settle(call)["player"]["origin_y"])
        cmd(f"fill -32 {base} -32 31 {base + 2} 31 red_concrete")
        cmd(f"fill -16 {base} -16 15 {base + 2} 15 emerald_block")
        for x, material in [(21, "red_concrete"), (2, "emerald_block")]:
            assert call("block", x, local, 0)["block"] == "minecraft:" + material
        call("save")
        photo("deck", base + 161, 90, outer=False)
        call("lod-distance", 40)
        photo("above", base + 390, 90, visible=True)
        photo("swapped", base + 4486, 90)
        photo("below", base - 390, -90, visible=True)
        # Use the real item and camera. Stay below the deck at the same
        # position and look straight at its underside through the spyglass.
        cmd("gamemode creative")
        cmd("attribute @s minecraft:gravity base set 0")
        cmd(f"tp @s 0.5 {base - 390} 0.5 0 -90", 15)
        cmd("item replace entity @s weapon.mainhand with minecraft:spyglass")
        call("mouse", "right", "down")
        try:
            call("wait", 24)
            assert call("state").get("using")
            state = call("status")
            assert Decimal(state["player"]["global_y"]) == base - 390
            capture(call, "spyglass")
            record("spyglass", stats=state["lod"], y=state["player"]["global_y"])
        finally:
            call("mouse", "right", "up")
        cmd("gamemode spectator")
        cmd("attribute @s minecraft:gravity base set 0.08")
        photo("returned", base + 390, 90, visible=True)
        photo("mainland", 560, 75)
        photo("close", base + 161, 90, visible=True)
        cmd(f"fill -32 {base} -32 31 {base + 2} 31 air", 16)
        call("save")
        photo("removed", base + 390, 90)
        # Restore it, then publish only to loopback. The same integrated
        # world can still show the saved deck outside the simulation.
        cmd(f"tp @s 0.5 {base + 48} 0.5 0 90", 35)
        settle(call)
        cmd(f"fill -32 {base} -32 31 {base + 2} 31 red_concrete")
        cmd(f"fill -16 {base} -16 15 {base + 2} 15 emerald_block")
        call("save")
        photo("repaired", base + 390, 90, visible=True)
        assert 0 < call("lan", "open", 0, "commands")["port"] < 65536
        call("wait", 30)
        photo("published", base + 390, 90, visible=True)
        call("lod-distance", 0)
        call("wait", 15)
        assert "vertical" not in call("status")["lod"]
        call("save")


def precise_descent(launch, settle, record, capture):
    """Cross a frame by one representable step and edit the block our feet occupy."""

    def cmd(text):
        call("command", text)
        call("wait", 15)

    def check_position(band, phase):
        p = settle(call)["player"]
        block = int(p["origin_y"]) + math.floor(p["position"][1])
        expected = band + 31
        record(phase, player=p, block=str(block), expected=str(expected))
        assert block == expected, "Rounding crossed a block face during the shift"
        assert math.floor(Decimal(p["global_y"])) == expected
        assert int(p["origin_y"]) == band - 128
        return math.floor(p["position"][1])

    with launch("descent", "--maxless") as (call, _, _):
        cmd("gamemode spectator")
        for band in (0, 2**207, -(2**207)):
            cmd(f"tp @s 0.5 {band + 128} 0.5")
            cmd(f"tp @s 0.5 {band + 32} 0.5")
            p = settle(call)["player"]
            assert int(p["origin_y"]) == band and p["position"][1] == 32.0
            # The subtraction rounds to next_down(32), in block 31.
            cmd("tp @s ~ ~-0.000000000000004 ~")
            here = check_position(band, "crossed")
            cmd("setblock ~2 ~ ~ diamond_block")
            assert call("block", 2, here, 0)["block"] == "minecraft:diamond_block"
            assert call("block", 2, here + 1, 0)["block"] != "minecraft:diamond_block"
        call("save", timeout=120)
    with launch("reopen") as (call, _, _):
        here = check_position(-(2**207), "reopened")
        assert call("block", 2, here, 0)["block"] == "minecraft:diamond_block"


def exact_return(launch, settle, record, capture):
    """Use the in-game chat path without reading or writing the desktop clipboard."""

    def key(button, action="tap"):
        call("key", button, action)

    def chord(modifier, button):
        key(modifier, "down")
        try:
            key(button)
        finally:
            key(modifier, "up")

    def command(line, ticks=12):
        call("command", line)
        call("wait", ticks)

    def pose():
        state = call("status")
        return (state["dimension"], state["player"]["position"], state["player"].get("global_y"))

    def stage(value, label, compact=False):
        before = pose()
        key("t")
        call("wait", 3)
        assert call("status")["screen"] == "chat"
        if value is not None:
            call("type", value)
        else:
            chord("ctrl", "v")
        call("wait", 6)
        assert pose() == before, "Pasting must never dispatch a command"
        screen = call("screen")
        if compact:
            assert " #" in screen["chat_input"] and not screen.get("chat_paste_preview")
        else:
            assert screen["chat_input"] == "" and screen.get("chat_paste_preview")
            assert not screen.get("chat_suggestions")
        if label:
            capture(call, label)
        return before

    def copy_here(y, compact=False):
        assert call("status")["debug"].get("private_clipboard") is True
        chord("f3", "c")
        call("wait", 5)
        text = call("status")["debug"]["clipboard"]
        assert text.startswith("/execute in minecraft:overworld run tp @s ")
        if compact:
            assert text.split()[7].startswith("#") and len(text) < 256
        else:
            assert Decimal(text.split()[7]) == Decimal(y)
        return text

    def arrived(label, y, z, yaw=90.0, pitch=-30.0, *, x=0.5):
        call("wait", 31)
        state = settle(call)
        p = state["player"]
        record(
            label,
            dimension=state["dimension"],
            position=p["position"],
            digits=len(y.lstrip("-").split(".")[0]),
            last_digits=p.get("global_y", "")[-16:],
            angles=[state["yaw"], state["pitch"]],
        )
        assert state["dimension"] == "minecraft:overworld"
        assert Decimal(p["global_y"]) == Decimal(y), label
        assert p["position"][0] == x and p["position"][2] == z
        assert abs((state["yaw"] - yaw + 180) % 360 - 180) < 0.02
        assert abs(state["pitch"] - pitch) < 0.02

    def visit(y):
        return f"/execute in minecraft:overworld run tp @s 0.50 {y} 0.50 90.00 -30.00"

    # In the ordinary EditBox this paste ended in " 12", a different valid Z.
    y = "9" * 200 + ".12500"
    first = visit(y).replace(".12500 0.50", ".12500 12345.50")
    assert len(first) == 275 and first[:256].endswith(" 12")
    # Decimal(int) renders these without raising Python's text-to-int limit.
    edge = 1 << 32719
    wide = [
        (str(Decimal(10**4096)) + ".12500", "carry", "emerald_block"),
        (str(Decimal(edge - 1)) + ".12500", "upper", "gold_block"),
        (str(Decimal(-edge + 1)) + ".87500", "lower", "iron_block"),
        ("197381" * 3400 + ".12500", "multipart", "diamond_block"),
    ]
    with launch("waypoints", "--maxless") as (call, _, _):
        assert call("status")["debug"].get("private_clipboard") is True
        command("gamemode spectator")
        here = stage(first, "preview")
        key("escape")
        call("wait", 4)
        assert pose() == here and call("status")["screen"] == "playing"
        stage(first, None)
        key("enter")
        arrived("tail-intact", y, 12345.50)
        copied = copy_here(y)
        assert copied == first
        command("execute in minecraft:the_nether run tp @s 4.5 100 0.5", 40)
        assert pose()[0] == "minecraft:the_nether"
        stage(None, "from-nether")
        key("enter")
        arrived("clipboard-return", y, 12345.50)
        # Two-digit rounding would cross both horizontal block faces.
        edge_visit = f"/execute in minecraft:overworld run tp @s 7.999 {y} -1.001 90.00 -30.00"
        stage(edge_visit, None)
        key("enter")
        arrived("horizontal-edges", y, -1.001, x=7.999)
        assert copy_here(y) == edge_visit
        command("tp @s 0.5 100 0.5", 25)
        stage(None, None)
        key("enter")
        arrived("horizontal-edges-copied", y, -1.001, x=7.999)
        command("tp @s 0.5 100 0.5", 25)
        # A malformed tail must not allow a valid prefix to run.
        before = stage(first + " 4", None)
        key("enter")
        call("wait", 12)
        assert pose() == before
        if call("status")["screen"] == "chat":
            key("escape")
            call("wait", 4)
        for goal, label, material in wide:
            stage(visit(goal), "upper-preview" if label == "upper" else None)
            key("enter")
            arrived(label, goal, 0.5)
            # The two markers beside the former endpoints occupy independent sections.
            command(f"setblock ~2 ~ ~ {material}")
            copy_here(goal)
            command("tp @s 0.5 100 0.5", 25)
            stage(None, None)
            key("enter")
            arrived(label + "-copied", goal, 0.5)

        # This exact 32,511-digit input fits the command transport and
        # resolves to the compact region of the F3+C address space.
        extreme = 10**32511
        addresses = {}

        def confirm(sign, label):
            call("wait", 30)
            p = settle(call)["player"]
            origin = int(p["origin_hex"], 16)
            expected = extreme - 1 if sign > 0 else -extreme
            assert origin + math.floor(p["position"][1]) == expected
            assert p["position"][1] % 1 == 0.125
            assert p["global_y"].startswith("#")
            record(
                label,
                sign=sign,
                bits=origin.bit_length(),
                position=p["position"],
                address=p["global_y"],
            )

        for sign in (1, -1):
            text = "9" * 32511 + ".12500" if sign > 0 else "-" + "9" * 32511 + ".87500"
            stage(visit(text), None)
            key("enter")
            confirm(sign, "compact-arrival")
            addresses[sign] = copy_here(text, compact=True)
            token = addresses[sign].split()[7].split(".")[0]
            marker = "gold_block" if sign > 0 else "iron_block"
            here = math.floor(call("status")["player"]["position"][1])
            fill = f"/fill 2 {token} 0 3 {token} 0 {marker}"
            assert len(fill) < 256
            stage(fill, "short-edit" if sign > 0 else None, compact=True)
            assert call("screen")["chat_input"] == fill
            key("enter")
            call("wait", 14)
            for x in (2, 3):
                assert call("block", x, here, 0)["block"] == "minecraft:" + marker
            # Changing the digest but keeping the low 16 bits must never
            # grant access to the coincident block in the resident frame.
            fake = "#" + ("0" if token[1] != "0" else "1") + token[2:]
            command(f"setblock 2 {fake} 0 air")
            assert call("block", 2, here, 0)["block"] == "minecraft:" + marker
            record("resident-edit", sign=sign, chars=len(fill), wrong_interval_refused=True)
            command("tp @s 0.5 100 0.5", 25)
            stage(None, "short-address" if sign > 0 else None, compact=True)
            key("enter")
            confirm(sign, "compact-copied")
        call("save", timeout=120)
    with launch("verify") as (call, _, _):
        confirm(-1, "compact-resume")
        for sign in (1, -1):
            stage(addresses[sign], None, compact=True)
            key("enter")
            confirm(sign, "compact-revisit")
            here = math.floor(call("status")["player"]["position"][1])
            expected = "gold_block" if sign > 0 else "iron_block"
            for x in (2, 3):
                assert call("block", x, here, 0)["block"] == "minecraft:" + expected
        for goal, label, material in reversed(wide):
            stage(visit(goal), None)
            key("enter")
            arrived(label + "-restored", goal, 0.5)
            here = math.floor(call("status")["player"]["position"][1])
            assert call("block", 2, here, 0)["block"] == "minecraft:" + material


def pearls(launch, settle, record, capture):
    """Throw a real pearl at a 10,020-digit height and restart while it is stationary."""
    import gzip
    from pathlib import Path

    target = "7" * 10020

    def cmd(line, ticks=8):
        call("command", line)
        call("wait", ticks)

    def sample(name):
        p = call("status")["player"]
        s = call("simulation")
        pearls = [v for v in s.get("projectiles", []) if v["kind"] == "EnderPearl"]
        chat = [line[:102] for line in call("chat-log", 3)["chat"]]
        record(
            name,
            at=p["position"],
            delta=str(Decimal(p["global_y"]) - Decimal(target)),
            pearls=[v["position"] for v in pearls],
            messages=chat,
        )
        return p, pearls

    with launch("start", "--maxless", "--maxless-spacing", "4096") as (call, process, _):
        game = Path(process.args[process.args.index("--game-dir") + 1])
        cmd("gamemode spectator")
        cmd(f"tp @s 0.5 {target} 0.5 -90 -8", 30)
        p = settle(call, at_y=Decimal(target))["player"]
        assert Decimal(p["global_y"]) == Decimal(target)
        cmd("fill ~-4 ~ ~-4 ~30 ~12 ~4 air")
        cmd("fill ~-4 ~-1 ~-4 ~30 ~-1 ~4 smooth_stone")
        cmd("gamemode creative", 14)
        cmd("item replace entity @s weapon.mainhand with ender_pearl 3")
        call("look", -90, -8)
        call("wait", 7)
        call("mouse", "right", "click")
        call("wait", 3)
        cmd("tick freeze", 4)
        _, first = sample("throw")
        assert len(first) == 1
        cmd(
            "data merge entity @e[type=ender_pearl,limit=1] {NoGravity:1b,Motion:[0.0d,0.0d,0.0d]}",
            7,
        )
        _, held = sample("frozen")
        assert len(held) == 1
        cmd("tick unfreeze", 22)
        _, waiting = sample("waiting")
        assert len(waiting) == 1
        call("wait", 25)
        _, later = sample("stationary")
        assert len(later) == 1 and later[0]["position"] == waiting[0]["position"]
        capture(call, "thrown")
        call("save")
    (player,) = (game / "saves" / "Test" / "players" / "data").glob("*.dat")
    data = gzip.decompress(player.read_bytes())
    record(
        "tag",
        raw_bytes=len(data),
        disk_bytes=player.stat().st_size,
        anchors=data.count(b"MaxlessPearlOrigin"),
        refs=data.count(b"BlockV1"),
    )
    assert data.count(b"MaxlessPearlOrigin") == data.count(b"BlockV1") == 1
    with launch("restart") as (call, _, _):
        settle(call)
        call("wait", 28)
        _, reopened = sample("reopened")
        assert len(reopened) == 1 and reopened[0]["position"] == later[0]["position"]
        capture(call, "reloaded")
        cmd(
            "data merge entity @e[type=ender_pearl,limit=1] {NoGravity:0b,Motion:[0.0d,-0.25d,0.0d]}",
            40,
        )
        final, pearls = sample("arrived")
        assert not pearls
        assert final["position"][0] > 2
        assert abs(Decimal(final["global_y"]) - Decimal(target)) < 1
        call("save")


def weather(launch, settle, record, capture):
    """Glass and stone within one sky must still block rain across a window change."""
    _weather_station(launch, settle, record, capture, spacing=4096)


def weather_belts(launch, settle, record, capture):
    """Roofs above the source of a lower sky cannot stop that sky's precipitation."""
    _weather_station(launch, settle, record, capture, spacing=256)


def _weather_station(launch, settle, record, capture, spacing):
    failures = []

    def cmd(line, n=7):
        call("command", line)
        call("wait", n)

    def move(origin):
        cmd("gamemode spectator")
        y = 225 if origin else 159
        cmd(f"tp @s 0.5 {y} 0.5 0 0", 24)
        cmd("tp @s 0.5 193 0.5 0 0", 19)
        p = settle(call)["player"]
        assert int(p["origin_y"]) == origin and float(p["global_y"]) == 193, p

    def check(name, expected):
        cmd("gamemode creative", 13)
        cmd("item replace entity @s weapon.mainhand with minecraft:trident")
        cmd("enchant @s minecraft:riptide 3", 14)
        call("look", 0, 0)
        call("wait", 7)
        s = settle(call)
        local = int(s["player"]["position"][1])
        assert float(s["player"]["global_y"]) == 193
        light = call("light", 0, local, 0, 0, local, 0)
        capture(call, name)
        # Actual Riptide use checks whether both sides report rain at this block.
        call("mouse", "right", "down")
        try:
            call("wait", 5)
            using = bool(call("status")["using"])
            (guest,) = call("lan", "status")["guests"]
            active = bool(guest["using"])
        finally:
            call("mouse", "right", "up")
        call("wait", 12)
        record(
            name,
            local=local,
            position=193,
            spacing=spacing,
            client=using,
            server=active,
            expected=expected,
            light=light,
            weather=s["weather"],
            chat=call("chat-log", 2)["chat"],
        )
        if using != expected or active != expected or not s["weather"]["raining"]:
            failures.append(name)

    with launch("station", "--maxless", "--maxless-spacing", str(spacing)) as (call, _, _):
        call("key", "f1", "tap")
        call("lan", "open", 0, "commands")
        call("wait", 18)
        for s in (
            "gamemode spectator",
            "gamerule random_tick_speed 0",
            "gamerule advance_time false",
            "time set 3800",
        ):
            cmd(s)
        move(0)
        cmd("fill -4 193 -4 4 447 4 air", 32)
        cmd("fill -6 192 -6 6 192 6 smooth_stone", 14)
        cmd("fillbiome -8 184 -8 7 207 7 minecraft:taiga", 14)
        # Duration in ticks. Maintain a storm for the entire series of visits.
        cmd("weather rain 12000", 128)
        check("snow-before", False)
        move(128)
        check("snow-after", False)
        move(128)
        cmd("fillbiome -8 184 -8 7 207 7 minecraft:plains", 20)
        check("exposed", True)
        for marker in ["glass", "smooth_stone"]:
            move(128)
            cmd("fill -4 500 -4 4 500 4 " + marker, 40)
            assert call("block", 0, 372, 0)["block"] == "minecraft:" + marker
            check(marker + "-resident", spacing == 256)
            move(0)
            check(marker + "-above", spacing == 256)
        call("save")
    with launch("return") as (call, _, _):
        call("key", "f1", "tap")
        call("lan", "open", 0, "commands")
        call("wait", 20)
        move(0)
        cmd("weather rain 12000", 120)
        check("reopened", spacing == 256)
        move(128)
        cmd("fill -4 500 -4 4 500 4 air", 42)
        move(0)
        check("reopened-clear", True)
        call("save")
    record("results", failures=failures)
    assert not failures, failures


def powers(launch, settle, record, capture):
    """Type exact arithmetic heights in an ordinary chat box in a fresh world."""
    with launch("power", "--maxless", "--maxless-spacing", "512") as (call, _, _):
        call("command", "gamemode spectator")
        call("wait", 20)
        locations = [
            ("#2^207+270.125", 207, 1, 270, "gold_block"),
            ("#-2^207-12.875", 207, -1, -13, "iron_block"),
            ("#2^8388606+270.125", 8388606, 1, 270, "emerald_block"),
            ("#-2^8388606-12.875", 8388606, -1, -13, "diamond_block"),
        ]

        def enter(text):
            call("key", "t", "tap")
            call("wait", 3)
            call("type", text)
            call("wait", 4)
            assert call("screen")["chat_input"] == text
            if text.startswith("/tp @s 0.5 #2^207+"):
                capture(call, "power-input")
            call("key", "enter", "tap")
            call("wait", 35)

        def confirm(case, label):
            token, shift, sign, offset, _ = case
            p = settle(call, timeout=130)["player"]
            origin = int(p["origin_hex"], 16) if p.get("origin_hex") else int(p["origin_y"])
            local = p["position"][1]
            correct = origin - (sign << shift) + math.floor(local) == offset
            record(label, token=token, bits=origin.bit_length(), local=local, correct=correct)
            assert correct and local % 1 == 0.125
            return math.floor(local)

        for case in locations:
            enter(f"/tp @s 0.5 {case[0]} 0.5")
            here = confirm(case, "arrived")
            message = call("chat-log", 1)["chat"][-1]
            assert case[0] in message and len(message) < 116, message
            record("readable", token=case[0], text=message)
            call("key", "f3", "tap")
            call("wait", 12)
            capture(call, "height-" + case[-1])
            call("key", "f3", "tap")
            call("wait", 6)
            call("command", f"setblock ~2 ~ ~ {case[-1]}")
            call("wait", 12)
            assert call("block", 2, here, 0)["block"] == "minecraft:" + case[-1]
        before = call("status")["player"]["global_y"]
        for line in (
            "tp @s 0.5 #2^8388607 0.5",
            "tp @s 0.5 #2^207+65536 0.5",
            "tp @a 0.5 #2^207 0.5",
            "tp @s 0.5 #2^-7 0.5",
        ):
            call("command", line)
            call("wait", 10)
            assert call("status")["player"]["global_y"] == before
        record("refused", attempts=4)
        call("save")
    with launch("restart") as (call, _, _):
        confirm(locations[-1], "restored")
        for case in locations:
            call("command", f"tp @s 0.5 {case[0]} 0.5")
            call("wait", 32)
            here = confirm(case, "revisited")
            assert call("block", 2, here, 0)["block"] == "minecraft:" + case[-1]
        call("save")


def crosshair(launch, settle, record, capture):
    """Complete both corners of a fill on a real target across a 16-bit carry."""
    import hashlib

    def marker(y):
        if abs(y).bit_length() < 240:
            return str(y)
        n = ((y if y >= 0 else ~y).bit_length() + 8) // 8
        prefix = y.to_bytes(n, "big", signed=True)[:-2]
        return "#" + hashlib.sha256(prefix).hexdigest() + ":" + str(y % 65536)

    def cmd(t, ticks=6):
        call("command", t)
        call("wait", ticks)

    def key(name):
        call("key", name, "tap")
        call("wait", 4)

    def complete(target, position):
        samples = []
        for _ in range(6):
            current = call("screen")
            samples.append(current.get("chat_input", ""))
            if samples[-1].strip() == target:
                record(position, cycle=samples)
                return
            key("tab")
        record(position + "-failure", cycle=samples)
        capture(call, position + "-failure")
        raise AssertionError(target)

    with launch("chat", "--maxless") as (call, _, _):
        for labid, start in [
            ("ordinary", 105),
            ("high", 1 << 380),
            ("low", -(1 << 380)),
            ("wide", 1 << 33008),
        ]:
            cmd("gamemode spectator")
            cmd(f"tp @s 0.5 {Decimal(start)} 0.5 -90 0", 32)
            p = settle(call, at_y=Decimal(start))["player"]
            assert Decimal(p["global_y"]) == Decimal(start)
            local = int(p["position"][1])
            cmd("fill ~-2 ~-2 ~-2 ~6 ~4 ~2 air")
            cmd("fill ~-2 ~-1 ~-2 ~6 ~-1 ~2 stone")
            cmd("gamemode creative", 9)
            call("look", -90, 90)
            call("wait", 9)
            assert call("block", 0, local - 1, 0)["block"] == "minecraft:stone"
            target = "0 " + marker(start - 1) + " 0"
            key("t")
            call("type", "/fill ")
            call("wait", 6)
            if labid in ("ordinary", "high"):
                capture(call, labid + "-first")
            first = "/fill " + target
            complete(first, labid + "-first")
            call("type", " ")
            call("wait", 6)
            full = first + " " + target
            complete(full, labid + "-second")
            call("type", " gold_block")
            call("wait", 4)
            assert call("screen")["chat_input"] == full + " gold_block"
            capture(call, labid + "-accepted")
            key("enter")
            call("wait", 10)
            assert call("block", 0, local - 1, 0)["block"] == "minecraft:gold_block"
            record(labid + "-placed", block_y=local - 1, origin_bits=abs(start).bit_length())
        call("save")


def map_markers(launch, settle, record, capture):
    """Mark a banner, rise past a boundary and read the same map after a full restart."""

    def command(text, cycles=8):
        call("command", text)
        call("wait", cycles)

    def visible(label):
        s = settle(call)
        maps = s.get("maps", [])
        p = s["player"]
        record(
            label,
            y=p["global_y"],
            origin=p["origin_y"],
            held=s.get("held", {}).get("item"),
            maps=maps,
        )
        assert len(maps) == 1 and maps[0]["pixels"] > 3000, maps
        if label in ("marked", "restarted"):
            capture(call, label)
        return "map/decorations/red_banner" in maps[0]["decorations"]

    def mark():
        o = int(call("status")["player"]["origin_y"])
        call("look-at", 0.5, 215.8 - o, 2.5)
        call("wait", 8)
        call("use-item")
        call("wait", 56)

    with launch("first", "--maxless", "--maxless-spacing", "4096") as (call, _, _):
        for text in [
            "difficulty peaceful",
            "gamemode spectator",
            "tp @s 0.5 215 0.5",
            "fill -5 215 -5 5 222 5 air",
            "fill -4 214 -4 4 214 4 stone",
            "setblock 0 215 2 red_banner",
            "clear @s",
            "gamemode survival",
            "item replace entity @s weapon.mainhand with minecraft:map",
        ]:
            command(text)
        row = settle(call)
        assert row["player"]["origin_y"] == "0"
        assert call("block", 0, 215, 2)["block"] == "minecraft:red_banner"
        call("look-at", 5.5, 216.6, 0.5)
        call("wait", 8)
        call("use-item")
        call("wait", 61)
        assert not visible("unmarked")
        mark()
        assert visible("marked")
        call("save", timeout=120)
        command("gamemode creative")
        command("tp @s 0.5 228 0.5", 24)
        call("wait", 48)
        # Maintain the new window and stand at the same block as before.
        command("tp @s 0.5 215 0.5", 26)
        command("gamemode survival", 65)
        assert visible("shifted")
        s = call("status")
        o = int(s["player"]["origin_y"])
        assert o == 128 and call("block", 0, 215 - o, 2)["block"] == "minecraft:red_banner"
        call("save", timeout=80)
    with launch("again") as (call, _, _):
        call("wait", 80)
        assert visible("restarted")
        mark()
        assert not visible("toggle")
        mark()
        assert visible("restore")
        command("setblock 0 215 2 air", 67)
        assert not visible("removed")
        call("save", timeout=80)


def nested(launch, settle, record, capture):
    """Carry a charge, a resident bee and a vibration through both sides of a stride."""
    # Long delays keep the normal timers from finishing while the clients restart.
    fixtures = [
        (
            1,
            "sculk_catalyst{cursors:[{pos:[I;4,200,4],charge:100,decay_delay:1,update_delay:50000}]}",
            "cursors[0].pos",
            200,
        ),
        (
            3,
            'beehive{flower_pos:[I;3,201,5],bees:[{entity_data:{id:"minecraft:bee",flower_pos:[I;3,206,3]},ticks_in_hive:0,min_ticks_in_hive:50000}]}',
            "bees[0].entity_data.flower_pos",
            206,
        ),
        (
            5,
            'sculk_sensor{listener:{event:{game_event:"minecraft:step",distance:3f,pos:[6.125d,201.25d,4.5d]},event_delay:50000}}',
            "listener.event.pos",
            201.25,
        ),
    ]
    failed = []

    def cmd(text, cycles=8):
        call("command", text)
        call("wait", cycles)
        return call("chat-log", 1)["chat"][0]

    def inspect(label, expected):
        player = settle(call)["player"]
        origin = int(player["origin_y"])
        assert origin == expected, (expected, player)
        values = []
        for x, kind, path, target in [*fixtures, (3, "beehive", "flower_pos", 201)]:
            block = call("block", x, 200 - origin, 0)["block"]
            reply = cmd(f"data get block {x} 200 0 {path}")
            parts = reply.rsplit("[", 1)[-1].rstrip("]").split(",")
            y = float(parts[1].strip().rstrip("dDfF")) if len(parts) == 3 else None
            ok = (
                block == "minecraft:" + kind.split("{")[0]
                and y is not None
                and y + origin == target
            )
            values.append(
                {
                    "block": block,
                    "path": path,
                    "reply": reply,
                    "y": y,
                    "expected": target - origin,
                    "ok": ok,
                }
            )
            if not ok:
                failed.append((label, path))
        record(label, origin=origin, values=values)

    def rise():
        prev = int(call("status")["player"]["origin_y"])
        call("key", "space", "down")
        try:
            for _ in range(66):
                call("wait", 2)
                if int(call("status")["player"]["origin_y"]) != prev:
                    break
        finally:
            call("key", "space", "up")
        call("wait", 24)

    with launch("loaded", "--maxless", "--maxless-spacing", "512") as (call, _, _):
        cmd("gamemode spectator")
        cmd("gamerule random_tick_speed 0")
        cmd("tp @s 0.5 217.5 0.5 -24 70", 24)
        assert settle(call)["player"]["origin_y"] == "0"
        for x, kind, _, _ in fixtures:
            record("placed", x=x, text=cmd(f"setblock {x} 200 0 minecraft:{kind}"))
        inspect("home", 0)
        call("save", timeout=80)
        rise()
        inspect("rose", 128)
        call("save", timeout=80)
    with launch("revisit") as (call, _, _):
        inspect("reopen", 128)
        cmd("tp @s 0.5 100 0.5", 35)
        inspect("returned", 0)
        call("save", timeout=80)
    record("projections", wrong=failed)
    assert not failed, failed


def currents(launch, settle, record, capture):
    """Lift a Survival player on a real column, then reverse and drain the shafts."""
    base = 2**207 + 1024
    up = "minecraft:bubble_column[drag=false]"
    down = "minecraft:bubble_column[drag=true]"
    water = "minecraft:water[level=0]"

    def command(line, ticks=6):
        call("command", line)
        call("wait", ticks)

    def travel(dy):
        command(f"tp @s 3.5 {base + dy + 96} -4.5 0 10", 20)
        assert int(settle(call)["player"]["origin_y"]) == base + dy

    def tube(low, high):
        command(f"fill -1 {base + low - 1} -1 5 {base + high} 1 glass")
        for x in [0, 4]:
            command(f"fill {x} {base + low} 0 {x} {base + high} 0 water")

    def check(label, expected, heights):
        offset = int(settle(call)["player"]["origin_y"]) - base
        states = {}
        for y in heights:
            assert -192 <= y - offset < 448
            states[y] = [call("block", x, y - offset, 0)["state"] for x in (0, 4)]
        record(label, offset=offset, states=states)
        assert all(pair == expected for pair in states.values()), (label, states)

    def ride(label, x, start, end):
        # Commands put the player inside the water. No movement inputs,
        # potion boosts or teleports during the trip itself.
        command(f"tp @s {x}.5 {base + start}.25 0.5 -180 -40", 20)
        settle(call)
        command("gamemode survival", 3)
        deadline = time.monotonic() + 400
        started = time.monotonic()
        direction = 1 if end > start else -1
        origins = []
        best = start
        changed = started
        samples = 0
        first = None
        low_health = 20
        while True:
            state = call("status")
            player = state["player"]
            y = float(Decimal(player["global_y"]) - base)
            current = int(player["origin_y"]) - base
            if first is None:
                first = y
            if not origins or current != origins[-1]:
                origins.append(current)
            samples += 1
            low_health = min(player["health"], low_health)
            assert player["health"] > 0, player
            now = time.monotonic()
            if direction * (y - best) > 0.1:
                best, changed = y, now
            if direction * (y - end) >= 0:
                break
            assert now < deadline and now - changed < 15, (label, player, origins)
            call("wait", 10)
        record(
            label,
            first=first,
            last=y,
            origins=origins,
            seconds=now - started,
            observations=samples,
            minimum_health=low_health,
        )
        assert direction * (y - first) > 800 and len(origins) >= 7
        assert all(b - a == direction * 128 for a, b in itertools.pairwise(origins))
        assert low_health == 20
        capture(call, label)
        command("gamemode spectator", 5)

    with launch("fill", "--maxless", "--maxless-spacing", "4096") as (call, _, _):
        for line in (
            "gamemode spectator",
            "gamerule random_tick_speed 0",
            "time set noon",
            "weather clear",
            "difficulty peaceful",
        ):
            command(line)
        travel(512)
        tube(400, 873)
        check("water-before", [water, water], [400, 448, 873])
        travel(0)
        tube(1, 399)
        check("water-below", [water, water], [1, 399, 400, 447])
        command(f"setblock 0 {base} 0 soul_sand")
        command(f"setblock 4 {base} 0 magma_block", 55)
        check("powered", [up, down], [1, 400, 447])
        call("save", timeout=100)
    with launch("ride") as (call, _, _):
        check("reloaded", [up, down], [1, 447])
        # Start low enough for the current itself to load all four new seams.
        ride("rise", 0, 4, 857)
        check("top", [up, down], [703, 704, 831, 832, 873])
        ride("descend", 4, 863, 20)
        travel(0)
        command(f"setblock 0 {base} 0 magma_block")
        command(f"setblock 4 {base} 0 stone", 60)
        check("reversed", [down, water], [1, 32, 447])
        for dy in [128, 256, 384, 512]:
            travel(dy)
            call("wait", 32)
            check(f"reconnect-{dy}", [down, water], [dy + 319, dy + 320, min(873, dy + 447)])
        call("save", timeout=100)
    with launch("recheck") as (call, _, _):
        check("saved-top", [down, water], [447, 448, 703, 704, 873])


def supports(launch, settle, record, capture):
    """Keep a working dropper and supported blocks intact when only their neighbor leaves."""
    base = -(2**207)
    high, low = base + 447, base - 64
    failures = []

    def command(text, ticks=6):
        call("command", text)
        call("wait", ticks)

    def travel(origin):
        command(f"tp @s 4.5 {origin + 96} -3.5 110 12", 22)
        player = settle(call, at_y=origin + 96)["player"]
        assert int(player["origin_y"]) == origin, player
        assert Decimal(player["global_y"]) == origin + 96

    def item(x, y, z):
        command(f"data get block {x} {y} {z} Items", 9)
        reply = call("chat-log", 1)["chat"][0]
        assert "block data" in reply and "[" in reply, reply
        return reply.rsplit("block data:", 1)[-1].strip()

    def cargo(stage, visible):
        up = item(0, high, 0)
        side = item(1, high, 4)
        target = item(0, high + 1, 0) if visible else None
        record(stage, dropper=up, horizontal=side, above=target)
        if (
            ("diamond" in up) == visible
            or "emerald" not in side
            or (visible and "diamond" not in target)
        ):
            failures.append(stage)

    def supported(stage, offset, present=True):
        states = [call("block", x, offset, 2)["block"] for x in (5, 9)]
        expected = ["minecraft:scaffolding", "minecraft:sand"] if present else ["minecraft:air"] * 2
        record(stage, states=states)
        if states != expected:
            failures.append(stage)

    with launch("face", "--maxless", "--maxless-spacing", "4096") as (call, _, _):
        for line in ["gamemode spectator", "gamerule random_tick_speed 0", "difficulty peaceful"]:
            command(line)
        travel(base + 128)
        command(f"fill -2 {high - 2} -2 4 {high + 2} 7 air")
        command(f"setblock 0 {high + 1} 0 chest")
        command(f"setblock 1 {high} 4 barrel")
        for z, facing, name in [(0, "up", "diamond"), (4, "east", "emerald")]:
            command(f"setblock 0 {high} {z} dropper[facing={facing}]")
            command(f"item replace block 0 {high} {z} container.0 with minecraft:{name}")
            assert name in item(0, high, z)
        command("tick freeze", 16)
        for z in [0, 4]:
            command(f"setblock -1 {high} {z} redstone_block")
        travel(base)
        command("tick step 8", 30)
        cargo("upper-hidden", False)
        travel(base + 128)
        command("tick step 8", 30)
        cargo("upper-returned", True)

        travel(base)
        command(f"fill 4 {low - 4} 0 11 {low + 3} 6 air")
        for x, block in [(5, "scaffolding"), (9, "sand")]:
            command(f"setblock {x} {low - 1} 2 stone")
            command(f"setblock {x} {low} 2 {block}")
        supported("lower-supported", -64)
        travel(base + 128)
        command("tick step 8", 30)
        supported("lower-hidden", -192)
        # Serialize ticks that came due while the supporting row was missing.
        call("save", timeout=120)
    with launch("reopen") as (call, _, _):
        command("tick freeze", 12)
        travel(base + 128)
        cargo("upper-reloaded", True)
        travel(base)
        command("tick step 8", 30)
        supported("lower-returned", -64)
        for x in (5, 9):
            assert call("block", x, -65, 2)["block"] == "minecraft:stone"
            command(f"setblock {x} {low - 1} 2 air")
        command("tick unfreeze", 42)
        supported("support-removed", -64, False)
        assert not failures, failures


def split_leads(launch, settle, record, _capture):
    """Keep UUID leads attached when only the holder leaves the vertical window."""
    failures = []
    flags = "NoGravity:1b,Invulnerable:1b,NoAI:1b,PersistenceRequired:1b"
    no_entity = "No entity was found"
    lead_drop = '@e[type=item,nbt={Item:{id:"minecraft:lead"}},limit=1]'

    def command(text, ticks=4):
        call("command", text)
        call("wait", ticks)

    def query(text):
        command(text)
        return call("chat-log", 1)["chat"][0]

    def selector(name):
        return f"@e[tag={name},limit=1]"

    def data(name, path):
        return query(f"data get entity {selector(name)} {path}")

    def value(reply):
        return reply.rsplit(": ", 1)[-1].replace(" ", "")

    def teleport(origin, local):
        target = origin + local
        command(f"tp @s 0.5 {target} 0.5", 22)
        player = settle(call)["player"]
        assert int(player["origin_y"]) == origin, player

    def cross(label, origin, step):
        # Approach the threshold within the current frame. Only the movement
        # key can trigger the actual change of origin.
        teleport(origin, 222 if step > 0 else 34)
        button = "space" if step > 0 else "shift"
        call("key", button, "down")
        try:
            for _ in range(40):
                call("wait", 2)
                player = call("status")["player"]
                if int(player["origin_y"]) != origin:
                    break
            else:
                raise AssertionError((label, "no vertical shift", player))
        finally:
            call("key", button, "up")
        player = settle(call)["player"]
        record(label, player=player, expected_origin=str(origin + step))
        assert int(player["origin_y"]) == origin + step, player

    def wait_through_timeout(label):
        def clock():
            reply = query("time query gametime")
            ticks = [int(part) for part in reply.split() if part.isdecimal()]
            assert len(ticks) == 1, reply
            return ticks[0]

        before = clock()
        call("wait", 144)
        elapsed = clock() - before
        record(label, server_ticks=elapsed)
        assert elapsed > 100, (label, elapsed)

    def summon(kind, name, uuid, x, y, z, *, leash=None, passengers=None):
        payload = f'Tags:["{name}"],UUID:{uuid},{flags}'
        if leash is not None:
            payload += f",leash:{{UUID:{leash}}}"
        if passengers is not None:
            payload += f",Passengers:[{passengers}]"
        command(f"summon minecraft:{kind} {x} {y} {z} {{{payload}}}")

    def observe(label, links, holders, *, visible):
        replies = {name: data(name, "leash.UUID") for name in links}
        bodies = {name: data(name, "UUID") for name in holders}
        drop = query(f"data get entity {lead_drop} Item.id")
        record(label, links=replies, holders=bodies, dropped_lead=drop)
        for name, uuid in links.items():
            if value(replies[name]) != uuid:
                failures.append((label, name, replies[name]))
        for name, uuid in holders.items():
            expected = uuid if visible else no_entity
            actual = value(bodies[name]) if visible else bodies[name]
            if actual != expected:
                failures.append((label, name, bodies[name]))
        if drop != no_entity:
            failures.append((label, "lead dropped", drop))

    def live_links(label, links):
        replies = {}
        for name, uuid in links.items():
            # Change the last chat line so a relation with no target cannot
            # reuse a previous successful UUID response.
            query("time query gametime")
            reply = query(f"execute as {selector(name)} on leasher run data get entity @s UUID")
            replies[name] = reply
            if value(reply) != uuid:
                failures.append((label, name, reply))
        record(label, leashers=replies)

    for sign, label in [(1, "up"), (-1, "down")]:
        origin = sign * (1 << 207)
        next_origin = origin + sign * 128
        edge = origin + (-64 if sign > 0 else 320)
        stem = f"lead_{label}"
        holder, pig, boat = (f"{stem}_{name}" for name in ("cow", "pig", "boat"))
        cow_uuid = f"[I;19,24,27,{825 if sign > 0 else 823}]"
        links = {pig: cow_uuid, boat: cow_uuid}
        holders = {holder: cow_uuid}
        mounted = sign > 0

        with launch(label, "--maxless", "--maxless-spacing", "4096") as (call, _, _):
            for line in [
                "gamemode spectator",
                "gamerule spawn_mobs false",
                "gamerule random_tick_speed 0",
            ]:
                command(line)
            teleport(origin, 128)
            command(f"fill 2 {edge - 5} 2 13 {edge + 5} 12 air")
            summon("cow", holder, cow_uuid, 6.5, edge - 2 * sign, 4.5)
            summon("pig", pig, f"[I;19,24,{sign},1]", 4.5, edge + sign, 4.5, leash=cow_uuid)
            summon("oak_boat", boat, f"[I;19,24,{sign},2]", 8.5, edge + sign, 4.5, leash=cow_uuid)
            if mounted:
                mount, rider, sheep = (f"{stem}_{name}" for name in ("mount", "rider", "sheep"))
                mount_uuid, rider_uuid = "[I;19,24,1,3]", "[I;19,24,1,4]"
                passenger = f'{{id:"minecraft:cow",Tags:["{rider}"],UUID:{rider_uuid},{flags}}}'
                summon("camel", mount, mount_uuid, 4.5, edge - 1, 9.5, passengers=passenger)
                summon("sheep", sheep, "[I;19,24,1,5]", 8.5, edge + 2, 9.5, leash=rider_uuid)
                links[sheep] = rider_uuid
                holders.update({mount: mount_uuid, rider: rider_uuid})
                assert value(data(mount, "Passengers[0].UUID")) == rider_uuid
                mount_y = float(value(data(mount, "Pos[1]")).removesuffix("d"))
                rider_y = float(value(data(rider, "Pos[1]")).removesuffix("d"))
                record("mounted-holder", mount_y=mount_y, rider_y=rider_y, cut=-64)
                assert mount_y < -64 <= rider_y, (mount_y, rider_y)
            prior_failures = len(failures)
            observe(label + "-connected", links, holders, visible=True)
            live_links(label + "-live-before", links)
            assert len(failures) == prior_failures, failures[prior_failures:]
            cross(label + "-leave", origin, sign * 128)
            observe(label + "-parked", links, holders, visible=False)
            wait_through_timeout(label + "-away-time")
            observe(label + "-after-timeout", links, holders, visible=False)
            call("save")

        with launch(label + "-restart") as (call, _, _):
            command("gamemode spectator")
            assert int(settle(call)["player"]["origin_y"]) == next_origin
            observe(label + "-reopened", links, holders, visible=False)
            cross(label + "-return", next_origin, -sign * 128)
            observe(label + "-reunited", links, holders, visible=True)
            live_links(label + "-live-after", links)
            if mounted:
                assert value(data(mount, "Passengers[0].UUID")) == rider_uuid

                # This UUID was never present. An ordinary unresolved lead
                # in the active frame must still expire and drop its item.
                control, missing = "lead_missing", "[I;19,24,1,7]"
                y = origin + 127
                command(f"fill 8 {y - 2} 8 10 {y + 3} 10 air")
                command(f"setblock 9 {y - 1} 9 stone")
                summon("pig", control, "[I;19,24,1,6]", 9.5, y, 9.5, leash=missing)
                assert value(data(control, "leash.UUID")) == missing
                wait_through_timeout("missing-holder-time")
                reply = data(control, "leash.UUID")
                drop = query(f"data get entity {lead_drop} Item.id")
                record("missing-holder", leash=reply, dropped_lead=drop)
                assert "Found no elements matching leash" in reply, reply
                assert "minecraft:lead" in drop, drop
    assert not failures, failures


def circuits(launch, settle, record, capture):
    """Freeze a powered but idle piston and a delayed repeater across real transfers."""
    base = -(2**207)
    y = base + 225

    def command(text, ticks=5):
        call("command", text)
        call("wait", ticks)

    def travel(origin, height=96):
        target = origin + height
        command(f"tp @s 4.5 {target} -5.5 110 12", 20)
        player = settle(call, at_y=target)["player"]
        record("teleport", origin=player["origin_y"], target=str(target), actual=player["global_y"])
        assert int(player["origin_y"]) == origin and Decimal(player["global_y"]) == target

    def inspect(label):
        origin = int(settle(call)["player"]["origin_y"])

        def at(x, z):
            return call("block", x, y - origin, z)["state"].removeprefix("minecraft:")

        row = [at(x, 1) for x in [-1, 0, 1, 2]] + [at(x, 5) for x in [-1, 0, 1]]
        record(label, origin=str(origin), states=row)
        return row

    def power(on):
        for z in [1, 5]:
            command(f"setblock -1 {y} {z} " + ("redstone_block" if on else "air"))

    def test(label, initial, leave):
        travel(base)
        command(f"fill -3 {y - 1} -1 4 {y + 3} 7 air")
        command(f"fill -3 {y - 1} -1 4 {y - 1} 7 stone")
        for x, z, name in [
            (0, 1, "sticky_piston[facing=east]"),
            (1, 1, "iron_block"),
            (0, 5, "repeater[facing=west,delay=4]"),
            (1, 5, "redstone_lamp"),
        ]:
            command(f"setblock {x} {y} {z} {name}")
        call("wait", 20)
        command("tick freeze", 14)
        power(True)
        if initial:
            command("tick step 1", 18)
        before = inspect(label + "-before")
        assert before[0] == before[4] == "redstone_block" and "lit=false" in before[-1]
        if leave:
            if not initial:
                # Skip the machine entirely while it waits. A decoy has identical
                # local coordinates in a completely different height interval.
                travel(-base)
                assert call("block", 0, 225, 1)["block"] == "minecraft:gold_block"
            travel(base + 128)
            after = inspect(label + "-frozen")
            if not initial:
                assert before == after
        command("tick step 12", 34)
        extended = inspect(label + "-on")
        assert "extended=true" in extended[1] and extended[2].startswith("piston_head")
        assert (
            extended[3] == "iron_block"
            and "powered=true" in extended[5]
            and "lit=true" in extended[6]
        )
        power(False)
        if initial:
            command("tick step 1", 19)
        waiting = inspect(label + "-waiting")
        if leave:
            travel(base)
            after = inspect(label + "-returned")
            if not initial:
                assert waiting == after
        command("tick unfreeze", 40)
        retracted = inspect(label + "-off")
        assert "extended=false" in retracted[1] and retracted[2:4] == ["iron_block", "air"]
        assert "powered=false" in retracted[5] and "lit=false" in retracted[6]
        return extended, retracted

    def boundary():
        # Freeze the activation of a downward piston and a timed water
        # update. Only the piston will lose its neighboring section.
        travel(base)
        edge = base - 64
        command(f"fill 7 {edge - 4} 2 11 {edge + 3} 6 air")
        command(f"setblock 9 {edge - 1} 4 iron_block")
        command(f"setblock 9 {edge} 4 sticky_piston[facing=down]")
        command(f"fill 7 {base + 206} 7 9 {base + 209} 9 glass")
        command(f"setblock 8 {base + 208} 8 air")
        command(f"setblock 8 {base + 206} 8 soul_sand")
        command(f"setblock 8 {base + 207} 8 water", 50)
        assert call("block", 8, 207, 8)["state"] == "minecraft:bubble_column[drag=false]"
        command("tick freeze", 15)
        command(f"setblock 8 {base + 208} 8 water")
        command(f"setblock 8 {edge} 4 redstone_block")
        travel(base + 128)
        command("tick step 1", 20)
        first = call("block", 8, 80, 8)["state"]
        at_edge = call("block", 9, -192, 4)["state"]
        command("tick step 8", 28)
        later = call("block", 8, 80, 8)["state"]
        record("at-boundary", first=first, later=later, piston=at_edge)
        assert "extended=false" in at_edge
        assert (
            first == "minecraft:water[level=0]" and later == "minecraft:bubble_column[drag=false]"
        )
        travel(base)
        command("tick unfreeze", 36)
        row = [call("block", 9, h, 4)["state"] for h in (-64, -65, -66)]
        record("restored-neighbor", column=row)
        assert (
            "extended=true" in row[0]
            and "piston_head" in row[1]
            and row[2] == "minecraft:iron_block"
        )

    with launch("circuit", "--maxless", "--maxless-spacing", "4096") as (call, _, _):
        for line in ["gamemode spectator", "gamerule random_tick_speed 0", "difficulty peaceful"]:
            command(line)
        travel(-base)
        command(f"setblock 0 {-base + 225} 1 gold_block")
        for n in [0, 1]:
            baseline = test(f"control-{n}", n, False)
            transfer = test(f"shift-{n}", n, True)
            assert transfer == baseline
        boundary()
        call("save", timeout=120)
    with launch("restart") as (call, _, _):
        assert inspect("reloaded") == baseline[1]
        travel(-base)
        assert call("block", 0, 225, 1)["block"] == "minecraft:gold_block"


CHECKS = {
    "circuits": circuits,
    "supports": supports,
    "split-leads": split_leads,
    "currents": currents,
    "map": map_markers,
    "nested": nested,
    "crosshair": crosshair,
    "powers": powers,
    "weather": weather,
    "weather-belts": weather_belts,
    "pearls": pearls,
    "exact-return": exact_return,
    "precise-descent": precise_descent,
    "vertical-view": vertical_view,
    "far-flight": far_flight,
    "far-terrain": far_terrain,
    "boosts": boosts,
    "dive": dive,
    "waterfall": waterfall,
    "eyes": eyes,
    "biomes": biomes,
    "biome-boundary": biome_boundary,
    "frame": frame,
    "progression": progression,
    "return-command": return_command,
}
