#!/usr/bin/env python3
"""Reject damaged, mixed and converted saves in the real native executable.

Run after maxless_e2e.py. --world and --ordinary point to its closed Test
directories in two separate isolated game/saves folders. Use the last closed
capacity test world for --wide. Only copies are opened.
"""

import argparse
import gzip
import hashlib
import json
import os
import shutil
import sqlite3
import subprocess
from pathlib import Path

from maxless_lan_e2e import game_env


def snapshot(world):
    # File ownership locks and SQLite's disposable shared-memory cache are transient.
    return {
        file.relative_to(world).as_posix(): hashlib.sha256(file.read_bytes()).hexdigest()
        for file in world.rglob("*")
        if file.is_file()
        and file.name not in {"session.lock", "terrain.sqlite3-shm"}
        and not (file.name == "terrain.sqlite3-wal" and file.stat().st_size == 0)
    }


def run(args):
    exe = args.bins.resolve() / ("horizon-client.exe" if os.name == "nt" else "horizon-client")
    resources = args.resources.resolve()
    out = args.out.resolve()
    sources = [args.world, args.ordinary]
    if args.wide:
        sources.append(args.wide)
    for source in sources:
        if not (source / "level.dat").is_file() or out.is_relative_to(source.resolve()):
            raise ValueError("Expected a closed test save and a separate output folder")
        for file in source.rglob("*"):
            if file.is_symlink() or getattr(file, "is_junction", lambda: False)():
                raise ValueError("This test accepts only ordinary fixture files")
    out.mkdir(exist_ok=False, parents=True)
    results = []
    for name, reason, options in (
        ("ordinary", "Choose a new world name", ["--maxless"]),
        ("no-store", "Maxless terrain is missing", []),
        ("no-header", "Missing Maxless world metadata", []),
        ("recipe", "Unsupported Maxless generator version", []),
        ("payload", "corrupt Maxless slab", []),
        ("player", "Cannot load Maxless player file", []),
        ("player-backup", "Cannot load Maxless player file", []),
        ("identity", "Maxless world ID", []),
        ("version", "unsupported or damaged Maxless store", []),
        ("v2", "Maxless storage v2 cannot open", []),
        ("v5", "unsupported or damaged Maxless store", []),
        ("prefix", "Invalid Maxless altitude prefix", []),
        ("options", "Maxless terrain settings", ["--maxless-spacing", "1024"]),
        ("convert", "uses Maxless section storage", None),
        ("convert-no-store", "uses Maxless section storage", None),
    ):
        if name == "prefix" and not args.wide:
            continue
        if args.only and args.only != name:
            continue
        case = out / name
        game = case / "game"
        save = game / "saves" / "Test"
        source = {"ordinary": args.ordinary, "prefix": args.wide}.get(name, args.world)
        omitted = {"session.lock"}
        if name in {"no-store", "convert-no-store"}:
            omitted.add("maxless")
        if name == "no-header":
            omitted.update({"level.dat", "level.dat_old"})
        shutil.copytree(source, save, ignore=shutil.ignore_patterns(*omitted))
        if name in ("player", "player-backup"):
            # Work on the freshly copied fixture only. A damaged address is
            # syntactically valid NBT. No healthy fallback means no first join.
            (main,) = (save / "players" / "data").glob("*.dat")
            raw = gzip.decompress(main.read_bytes())
            field = b"\x08\x00\rMaxlessOrigin"
            if raw.count(field) != 1:
                raise ValueError("Expected an ordinary decimal player fixture")
            start = raw.index(field) + len(field)
            length = int.from_bytes(raw[start : start + 2], "big")
            bad = gzip.compress(raw[:start] + b"\x00\x011" + raw[start + 2 + length :])
            main.with_suffix(".dat_old").write_bytes(bad)
            if name == "player":
                main.write_bytes(bad)
            else:
                main.unlink()
        if name == "recipe":
            for path in (save / "level.dat", save / "level.dat_old"):
                if not path.is_file():
                    continue
                header = gzip.decompress(path.read_bytes())
                field = b"\x03\x00\x09Generator"
                if header.count(field) != 1:
                    raise ValueError("Expected one generator version")
                at = header.index(field) + len(field)
                path.write_bytes(gzip.compress(header[:at] + bytes(4) + header[at + 4 :]))
        if name in {"identity", "version", "v2", "v5", "prefix", "payload"}:
            db = sqlite3.connect(
                (save / "maxless" / "terrain.sqlite3").as_uri() + "?mode=rw", uri=True
            )
            try:
                with db:
                    if name == "payload":
                        # Damage only the slab CRC. The DB header, frame metadata
                        # and SQLite's own integrity check must all still pass.
                        rows = db.execute(
                            "SELECT bottom,x,z,payload FROM slabs WHERE kind='region'"
                        ).fetchall()
                        if not rows:
                            raise ValueError("Expected persisted terrain edits in the test world")
                        for bottom, x, z, original in rows:
                            data = bytearray(original)
                            data[5] ^= 1
                            db.execute(
                                "UPDATE slabs SET payload=? WHERE kind='region' AND bottom=? AND x=? AND z=?",
                                (data, bottom, x, z),
                            )
                        if db.execute("PRAGMA quick_check").fetchone() != ("ok",):
                            raise ValueError("Fixture corruption affected SQLite itself")
                    elif name == "identity":
                        cursor = db.execute(
                            "UPDATE world SET identity = zeroblob(length(identity))"
                        )
                        if cursor.rowcount != 1:
                            raise ValueError("Expected one world identity")
                    elif name == "prefix":
                        if db.execute("UPDATE prefixes SET crc=(crc+1)%4294967296").rowcount < 1:
                            raise ValueError("The capacity fixture has no wide address")
                        if db.execute("PRAGMA quick_check").fetchone() != ("ok",):
                            raise ValueError("Fixture corruption affected SQLite itself")
                    elif name == "v5":
                        db.execute("PRAGMA user_version = 5")
                    elif name == "v2":
                        # Version 2 retained a smaller simulation layout.
                        db.execute("PRAGMA user_version = 2")
                    else:
                        db.execute("PRAGMA user_version = 999")
            finally:
                db.close()
        before = snapshot(save)
        env = game_env(case / "home")
        if options is None:
            cmd = [exe, "convert", save, "--into", "native", "--resources", resources]
        else:
            cmd = [
                exe,
                "--offscreen",
                "--game-dir",
                game,
                "--world",
                "Test",
                "--name",
                "MaxlessTest",
                "--resources",
                resources,
                "--render-distance",
                "3",
                "--world-frames",
                "2",
                "--timeout-seconds",
                "100",
                *options,
            ]
        with (case / "run.log").open("wb") as log:
            result = subprocess.run(
                cmd,
                env=env,
                cwd=game,
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=subprocess.STDOUT,
                timeout=135,
                check=False,
            )
        after = snapshot(save)
        changed = sorted(k for k in before.keys() | after.keys() if before.get(k) != after.get(k))
        log = (case / "run.log").read_text(encoding="utf-8", errors="replace")
        lines = [line for line in log.splitlines() if reason.casefold() in line.casefold()]
        recognized = bool(lines) and "panicked at" not in log and "timed out" not in log.lower()
        passed = result.returncode != 0 and recognized and not changed
        row = {
            "case": name,
            "passed": passed,
            "code": result.returncode,
            "expected_error": reason,
            "recognized": recognized,
            "changed": changed,
            "files": len(before),
        }
        print(json.dumps(row), flush=True)
        results.append(row)
        (out / "report.json").write_text(json.dumps(results, indent=2), encoding="utf-8")
    if not results:
        raise ValueError("Unknown recovery case")
    return int(not all(case["passed"] for case in results))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("bins", "resources", "out", "world", "ordinary"):
        parser.add_argument("--" + flag, type=Path, required=True)
    parser.add_argument("--wide", type=Path, help="a closed capacity test world")
    parser.add_argument("--only", help="run just one named recovery case")
    raise SystemExit(run(parser.parse_args()))
