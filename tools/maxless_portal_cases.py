"""Two live clients exercising Maxless portal destinations and passenger ownership."""


def exercise(report, connected, wait_for, check):
    def send(game, line, ticks=12):
        game.command(line)
        game.call("wait", ticks)

    def here(game, label, dim="overworld", y=None, x=None):
        def landed(row):
            return (
                row["dimension"] == "minecraft:" + dim
                and row["screen"] == "playing"
                and row["position"]
                and row["chunks"]
                and not row["terrain_loading"]
                and row["loaded"] is not False
                and not row["pending_chunks"]
                and (x is None or abs(row["position"][0] - x) < 0.01)
                and (y is None or abs(float(row["global_y"] or row["position"][1]) - y) < 0.01)
            )

        row = wait_for(label, game.read_position, landed, game.args.timeout)
        report.record(
            label,
            player=game.name,
            position=row["position"],
            global_y=row["global_y"],
            origin=row["origin_y"],
            riding=game.call("status").get("riding"),
        )
        return row

    def form(game, x, y, z, open_gate=True):
        send(game, f"fill {x - 3} {y} {z - 3} {x + 4} {y + 5} {z + 6} air", 5)
        send(game, f"fill {x - 3} {y - 1} {z - 3} {x + 4} {y - 1} {z + 6} smooth_stone", 5)
        send(game, f"fill {x - 1} {y - 1} {z} {x + 2} {y + 3} {z} obsidian", 5)
        if open_gate:
            fill_gate(game, x, y, z)
        else:
            send(game, f"fill {x} {y} {z} {x + 1} {y + 2} {z} air", 6)

    def fill_gate(game, x, y, z):
        send(game, f"fill {x} {y} {z} {x + 1} {y + 2} {z} minecraft:nether_portal[axis=x]", 9)

    def entry(game, y, label):
        send(game, "gamemode creative", 6)
        send(game, f"tp @s 1024.5 {y} 0.5")
        here(game, label + "-arriving", "the_nether")
        game.call("wait", 34)
        return here(game, label, "the_nether")

    def stacked(host, peer):
        for game in (host, peer):
            send(game, "gamemode spectator", 8)
        send(host, "difficulty peaceful")
        send(peer, "tp @s 1024.5 100 4.5 180 0")
        here(peer, "resident", y=100, x=1024.5)
        form(peer, 1024, 100, 0)
        send(host, "execute in minecraft:the_nether run tp @s 128.5 67 4.5")
        here(host, "builder", "the_nether", y=67, x=128.5)
        for level in (32, 100):
            form(host, 128, level, 0)
            check(
                host.call("block", 128, level, 0)["block"] == "minecraft:nether_portal",
                "Stacked gate absent",
            )
        form(host, 128, 67, 4, False)
        send(host, "execute in minecraft:overworld run tp @s 1028.5 100 0.5")
        here(host, "host-baseline", y=100)
        before = here(peer, "before-layout", y=100)
        send(host, "tp @s 1028.5 360 0.5")
        here(host, "pin", y=360)
        peer.call("wait", 18)
        shifted = here(peer, "after-layout", y=100)
        check(
            before["origin_y"] != shifted["origin_y"] and shifted["position"][1] < 32,
            "Stack did not move the local search point below both exits",
        )
        found = entry(peer, 100, "through-low")
        correct = 99.99 <= found["position"][1] <= 103.01
        report.data["stages"]["stable-nether-exit"] = "passed" if correct else "failed"
        send(peer, "gamemode spectator", 8)
        send(peer, "tp @s 128.5 67 6.5")
        here(peer, "dock", "the_nether", y=67)
        send(host, "tp @s 1024.5 1100 4.5 180 0")
        here(host, "other-end", y=1100)
        form(host, 1024, 1100, 0)
        entry(host, 1100, "through-high")
        send(host, "gamemode spectator")
        send(host, "tp @s 128.5 67 6.5")
        here(host, "meeting", "the_nether", y=67)
        send(host, 'summon minecraft:oak_boat 129 67 4.5 {Tags:["maxless_return"]}')
        for game in (peer, host):
            send(game, "gamemode creative")
            send(game, "ride @s mount @e[tag=maxless_return,limit=1]")
            here(game, "aboard", "the_nether")

        def riders():
            return [p.call("status").get("riding") for p in (host, peer)]

        seated = wait_for(
            "two riders",
            riders,
            lambda seats: seats[0] is not None and seats[0] == seats[1],
            report.args.timeout,
        )
        report.record("seated", ids=seated)
        fill_gate(host, 128, 67, 4)
        for game in (host, peer):
            here(game, "return-loading")
        host.call("wait", 45)
        states = [here(game, "returned") for game in (host, peer)]
        after = riders()
        report.record("after", ids=after)
        check(
            all(abs(float(s["global_y"]) - 100) < 4 for s in states),
            "Riders arrived in different frames or away from first rider's return",
        )
        check(after[0] is not None and after[0] == after[1], "Lost one or both seats")
        report.data["stages"]["vehicle-return"] = "passed"

    def last_rider(host, peer):
        for game in (host, peer):
            send(game, "gamemode spectator", 6)
        send(host, "difficulty peaceful")
        send(host, "tp @s 0.5 100 0.5")
        here(host, "pin", y=100)
        send(peer, "tp @s 1024.5 1100 3.5 180 0", 20)
        here(peer, "visitor", y=1100, x=1024.5)
        form(peer, 1024, 1100, 0, False)
        send(peer, 'summon minecraft:oak_boat 1025 1100 0.5 {Tags:["maxless_out"]}')
        send(peer, "gamemode creative")
        send(peer, "ride @s mount @e[tag=maxless_out,limit=1]")
        here(peer, "seated")
        before = peer.call("status").get("riding")
        check(before is not None, "Did not board the boat")
        fill_gate(peer, 1024, 1100, 0)
        here(peer, "arriving", "the_nether")
        peer.call("wait", 60)
        here(peer, "landed", "the_nether")
        after = peer.call("status").get("riding")
        here(host, "home", y=100)
        report.record("cold-trip", before=before, after=after)
        check(after is not None, "Last rider left the mount in the old window")
        report.data["stages"]["cold-return"] = "passed"

    def empty_return(host, peer):
        for game in (host, peer):
            send(game, "gamemode spectator", 6)
        send(host, "difficulty peaceful")
        send(host, "tp @s 0.5 1384 0.5")
        here(host, "pin", y=1384)
        send(peer, "tp @s 1024.5 1124 4.5 180 0", 20)
        here(peer, "tester", y=1124)
        form(peer, 1024, 1124, 0)
        entry(peer, 1124, "outbound")
        send(peer, "gamemode spectator")
        send(peer, "tp @s 256.5 67 4.5")
        here(peer, "other-side", "the_nether", y=67, x=256.5)
        form(peer, 256, 67, 0)
        send(peer, "gamemode creative")
        send(peer, "tp @s 256.5 67 0.5")
        here(peer, "incoming")
        peer.call("wait", 46)
        row = here(peer, "arrived")
        check(
            abs(float(row["global_y"]) - 1124) < 0.01,
            "Empty return gate used a frame-relative lower bound",
        )
        report.data["stages"]["empty-return"] = "passed"

    scenarios = {
        "portal-stack": stacked,
        "portal-boat": last_rider,
        "portal-empty": empty_return,
    }
    with connected(report, "first") as pair:
        scenarios[report.args.scenario](*pair)
