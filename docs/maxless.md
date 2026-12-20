# Horizon Maxless

Maxless is an opt-in Overworld type for this fork. A high or deep position is an address, never a request to generate the terrain between spawn and the player.

## Playing

Choose **Singleplayer → Create New World → World → World Type → Maxless**. Leave **Floor** and **Ceiling** on **Unlimited** to travel in both directions, or click either to choose a bedrock boundary. **Sky spacing** sets the distance in blocks between island belts. Smaller values bring islands closer. The seed determines the starting meadow, coastline, underground galleries and the shape of each archipelago. **Structures** controls the ruins. The Nether and End keep their native generation.

The second terrain recipe adds coastal coves, arches, overhangs, hanging gardens of glow berries and limestone chambers. This is a separate generation type. It does not change existing standard worlds. During development the generator version and data format changed. Old test saves are intentionally rejected to prevent silent changes to unexplored terrain beside saved edits.

A direct launch with prepared 26.3 resources can also create a world.

```powershell
.\horizon-client.exe --resources <resources> --game-dir <folder> --world Maxless --maxless --creative
```

Optional creation flags are `--maxless-spacing 256`, `--maxless-floor -1024` and `--maxless-ceiling 4096`. Omit both boundaries for unrestricted travel. Spacing accepts 128 to 4096. Bedrock caps must leave the starting region from 0 through 128 available. Change the world name to try a different recipe. Reopen an existing Maxless world by name without supplying the flags again.

Press **F3** to see global altitude. For numbers longer than 68 whole digits the panel retains the ends and shows the number of hidden digits in brackets. **F3+C** copies a teleport command with the whole coordinate. A particularly long command may exceed the game's chat input limit. With cheats enabled, `/gamemode spectator` enables safe exploration inside solid rock. Try `/tp @s 0.5 -9223372036854775808.25 0.5` or `/tp @s 0.5 18446744073709551616.125 0.5`. Decimal fractions remain local to the addressed block. The world may contain stone or open air at an arbitrary destination. Find suitable ground before returning to survival.

### A tour of the terrain

For this route create a Creative world with seed `671233`, sky spacing `512` and unlimited bounds. Enable commands. Use `/gamemode spectator` to travel through rock, then paste a destination. Use `/effect give @s minecraft:night_vision 600 0 true` for the cave interiors.

| View | Command |
| --- | --- |
| Main island chain | `/tp @s 102 797.4 316 107.2 37.1` |
| Above 2²⁰⁷ | `/tp @s -393.5 205688069665150755269371147819668813122841983204197482918576398.125 -338.5 117 14` |
| Through the arch | `/tp @s -114.9 760.6 226.6 -120.4 4.3` |
| Tidal inlet | `/tp @s 5.1 92.4 -25.3 -55.6 30.8` |
| Hanging roots | `/tp @s 9.1 -906.4 37.8 -18.8 9.3` |
| Dripstone | `/tp @s 2.5 -948.9 -21.0 113.0 5.7` |
| Below −2²⁰⁷ | `/tp @s -143.5 -205688069665150755269371147819668813122841983204197482918576140 167.5 -78 15` |
| Back over spawn | `/tp @s 0.5 90 0.5 0 45` |

Use `/gamemode creative` above the meadow to resume building. Ordinary controls still apply. Double-tap Space to toggle creative flight, hold Space to rise and hold Left Shift to descend.

## Storage and recovery

Use a new world. The Maxless series in `level.dat` identifies the world ID, generator recipe, signed frame origin and seed. The database verifies the world ID, recipe, seed and data version on open. This protects worlds that share a seed against an accidental database swap. The authoritative block, entity and point-of-interest records are in `maxless/terrain.sqlite3`. Keep the whole save together, including player files, dimension data and any SQLite sidecars. Exit the game and verify the process has closed before copying a backup. Restore the whole folder to a new name for testing. Never copy only the DB, discard the journal, or repair a missing file by creating an empty one.

The ordinary Anvil and Horizon native converters, vanilla clients opening a save directly and Realms uploads cannot represent these records. Maxless does not convert existing saves in place. A server is authoritative for vertical travel. Peers that do not negotiate the Maxless extension have only a local coordinate display.

## Hosting

All players should use the same Maxless build. The server negotiates version 3 of `horizon:maxless_origin` with each client. The marker distinguishes a join, continuous travel, a jump and a change of frame while riding. It only travels from the server to the client. Singleplayer runs its own integrated server. Opening a Maxless world to LAN uses the same vertical address protocol. Use a new world name for your first dedicated server. For the engine's direct dedicated mode, set these values in `server.properties` before creating the world.

```properties
level-type=maxless:terrain
generator-settings={"spacing":512}
generate-structures=true
```

When using the separate Horizon supervisor, put the equivalent values in the existing `[world]` section of `server.toml`. That supervisor regenerates `server.properties` when it starts.

```toml
[world]
level_type = "maxless:terrain"
generator_settings = '{"spacing":512}'
generate_structures = true
```

Use `{}` for the default recipe. To create a bounded world the settings object can also contain `"floor":-1024` or `"ceiling":4096`. Omit a bound to leave that direction open. Decimal strings are accepted for very large bounds. A superflat generator settings object is not a Maxless recipe. The server uses standard Overworld dimension definitions for the local simulation and supplies its own terrain provider. Maxless keeps each active window under one simulation owner, while generation and rendering can still use their worker threads.

## Why a sliding frame

Horizon 26.3 already uses immutable, shared, palette-compressed 16³ sections. Its block packets encode 12 Y bits. Its section arrays, collision queries, heightmaps, lighting and render jobs refer to a bounded local column. Merely increasing a build-height constant would eventually wrap the wire coordinate and allocate or traverse the intervening sections. A global `f64` would stop distinguishing adjacent integers beyond 2⁵³ and lose fractional movement earlier. See [Horizon world generation](https://github.com/horizon-rust/horizon/blob/752420147dae5543bc945ee0806405c4e0ebaa3a/docs/world-generation.md), [Horizon column representation](../crates/horizon-client-render/src/chunk.rs) and the [large-world precision analysis](https://docs.godotengine.org/en/stable/tutorials/physics/large_world_coordinates.html).

The address model is `global Y = origin + local Y`. The origin is an arbitrary precision signed integer divisible by 128. The integer global part never passes through a float. The local player retains a floating-point displacement inside an ordinary -64 through 319 Overworld. At the movement thresholds the next origin is chosen by flooring (Y − 64) / 128 and multiplying by 128. The destination is in 64 through 191, leaving a guard on both sides. Hysteresis reduces back-and-forth changes when a player reverses direction. A distant jump takes one placement regardless of the number of intervening frames.

Each column spans three groups of eight sections. A one-stride move reuses the addresses of two groups. A slab is persisted under record kind, signed absolute bottom, chunk X and chunk Z. Block entities, scheduled ticks, POIs, entities and their passengers use the slab's coordinate system when restored into a different local frame. A saved all-air section is meaningful. It can represent a fully excavated volume. Only a missing slab may be regenerated. SQLite's [write-ahead log](https://www.sqlite.org/wal.html) and transactions protect a batch. The save barrier precedes a change in writer ownership. The player record captures its own frame together with its position.

### Movement across a boundary

A one-step vertical move shares 256 of 384 blocks of height with the old view. The client can transfer confirmed sections and their render buffers in that overlap, discard stale jobs and continue moving while the server supplies fresh chunks. It clears unconfirmed data on a correction. Before waiting on disk the server tells the client to hold motion in the old view. A timeout prevents a lost update from freezing input indefinitely. For ordinary flight a small history of sent positions lets the client recognize a server position sampled before a slow save. The client still acknowledges the actual authoritative teleport. The server then validates subsequent movement. Explicit jumps, missing matches and large discrepancies use the new server position. For mounted crossings, a short grace period allows the replacement entity and seat to arrive.

The server can carry up to 128 neighboring columns and 16 MiB of section data through an adjacent move. It reuses the overlap only after the outgoing writer saves. Saved edits take priority over the generated base, including air. The server can still pause on a busy disk. A larger view, slow storage or many active players can make that pause visible.

## Players at different heights

The server chooses windows from absolute positions. The local player record and the exact origin travel together. Before a returning player is placed, their saved origin takes precedence over the cursor left by the last active player. A new player starts at the world spawn's origin. Close players share one simulation. Distant players can be at the same horizontal location and even the same local Y without sharing a column.

A 384-block window made of three aligned slabs admits exactly three choices of origin for any given block. Sort players by absolute block height. Two consecutive players must either use the same origin or use increasing origins at least 384 apart. These constraints suffice because the windows are ordered. For each of the three choices, the server keeps the least-cost prefix ending at that choice. There are at most nine transitions per player after sorting. A legal assignment always exists because a tiling by 384-block windows covers the whole integer line.

The cost first minimizes the sum of squared shortfalls from a 64-block margin, then the number of windows, placements outside the preferred band, changes from preferred origins and finally distance from the center. The recurrence is optimal **for this cost and these aligned windows**. An independent exhaustive search checks it on six-player samples.

There is a sharp bound on the minimum number of whole blocks between a player's foot block and the nearer window edge. One player can always get 128 by choosing the middle slab. At Y = 64 no choice can do better. Two can always get 64. Consider the three tilings with window starts congruent to −64, 64 or 192 modulo 384. The 64 blocks on either side of each boundary together span 128 blocks. So each player rules out at most one of the three tilings. At least one tiling remains for two players. The dynamic program can use that tiling and therefore always reaches zero margin penalty for a pair. At Y = 0 and 128 the best attainable minimum is exactly 64, even allowing disjoint windows with different phases. Exhausting the nine choices for the pair checks that upper bound.

Three players at Y = −64, 64 and 192 can force a zero margin. Each adjacent gap is exactly one slab. Any cut between those occupants puts the next one on the first block of a window, and a single window covering them starts at −64. This is a limit of the particular aligned, single-writer layout. It makes no assertion about other architectures. Physical simulation and visibility stop at separate active windows' boundaries. Widely separated groups cost more than a single shared window, in proportion to the number of active windows and their chunk sets.

A secondary window uses a temporary internal server level name. The allocator reuses small slot numbers and never interns a decimal altitude. Public player data and the client still use the Overworld name. Every departing writer drains before an incoming reader can overlap its slabs. Raid records use their center's owning slab. Window-specific tickets live below the save's `maxless/windows` directory.

## Alternatives and evidence

| Approach | What it does well | Constraint in Horizon |
| --- | --- | --- |
| Tall dense columns | Keeps most vanilla algorithms | Linear cost in configured height, bounded packet range and long vertical searches |
| Independent cubes across every system | Natural 3D scheduling and arbitrary vertical neighborhoods | Requires replacing chunk tickets, packet framing, light, terrain and save APIs together |
| Sparse voxel octrees or shared subtrees | Compact empty space and efficient ray traversal | Managing frequently edited blocks, ticks and palette identities still needs a mutable authoritative store |
| GPU density generation | Large parallel sample grids | Server simulation and authoritative block edits require CPU-visible categorical block states and stable generator outputs |
| Section storage with a moving native column | Direct jumps and ordinary simulation, including collision and block updates | Frame changes must synchronize clients, invalidate stale caches, and preserve overlapping edits |

[Cubic Chunks' generator contract](https://raw.githubusercontent.com/OpenCubicChunks/CubicChunks/MC_1.12/CubicChunksAPI/src/main/java/io/github/opencubicchunks/cubicchunks/api/worldgen/ICubeGenerator.java) and [RegionLib's signed addressing](https://raw.githubusercontent.com/OpenCubicChunks/RegionLib/master/src/main/java/cubicchunks/regionlib/impl/EntryLocation3D.java) informed the storage split. [Voxel Tools' feature boundary discussion](https://voxel-tools.readthedocs.io/en/latest/procedural_generation/#handling-block-boundaries-with-voxel-structures) explains why a tree or structure needs a bounded source neighborhood, including anchors outside the volume being filled. Maxless derives its lattice seeds from all signed coordinate limbs, evaluates only local noise fractions, and clips features into each requested volume. The generator has no dependency on the order neighboring frames were visited. The 64-bit terrain hash can collide, so arbitrary coordinate precision does not imply globally unique content.

[Laine and Karras](https://pubmed.ncbi.nlm.nih.gov/21041879/) analyze sparse voxel traversal. [GPU Gems 3](https://developer.nvidia.com/gpugems/gpugems3/part-i-geometry/chapter-1-generating-complex-procedural-terrains-using-gpu) describes density-based terrain blocks and their construction. Both are relevant to acceleration. Neither supplies a drop-in mutable simulation and packet format for the existing game. The table is an engineering comparison. Only implementations with recorded timings should be read as measured results.

## Daylight

A local algorithm cannot, for arbitrary overhead terrain, decide whether a ray remains empty all the way to positive infinity. For any finite sequence of samples, consider a second world identical at every sample with an opaque block beyond the highest one. The two observations agree but the true infinite ray differs. A conventional infinite-sky query needs extra information or constraints.

Maxless uses one sky per island belt. Source heights are absolute, halfway between consecutive nominal belts. The mainland shares the first belt's sky. Intrinsic direct sky ends at global Y = −256. Ordinary attenuation and block emission continue beyond that boundary. Saved overhead sections replace procedural ones up to the controlling source. A roof above a different sky belongs to that sky. The source rule applies to initial lighting and incremental edits. [Cubic Chunks' opacity segments](https://raw.githubusercontent.com/OpenCubicChunks/CubicChunks/MC_1.12/src/main/java/io/github/opencubicchunks/cubicchunks/core/world/ServerHeightMap.java) and [ScalableLux's discussion of source detection and propagation](https://raw.githubusercontent.com/RelativityMC/ScalableLux/ver/26.3.0/TECHNICAL_DETAILS.md) illustrate those separate problems.

## Bounds on work

Let C be the number of requested horizontal columns, S = 24 the active section count per column, B the byte length of the signed vertical address, and N the stored record count. Exactly representing one of M possible altitudes takes at least ⌈log₂ M⌉ bits. Arbitrary precision necessarily has some address cost. Slab keys use O(B) bytes. A directory organized as a B-tree takes a logarithmic number of page visits in N for a point lookup, with key comparison sensitive to B. The number of resident terrain section slots is C × S, plus bounded work queues, halos, and temporary handoff storage. The generator's lookahead depends on configured spacing. No term requires iterating from the destination back to zero. A completely specified dense block output has a lower bound proportional to the number of values written. Uniform and compressed sections can avoid materializing that output.

Command input accepts up to 4,096 digits in the whole part and 12 fractional digits. The play-channel decoder and save reader accept signed origins with at most 8,192 digits. The extra room lets ordinary movement carry into another digit. Chat, command blocks and individual transports have their own input lengths. The control interface returns `player.origin_y` and `player.global_y` as decimal strings, while `player.position`, block probes and low-level mod APIs remain local to the currently resident world. Use absolute integer Y in player commands such as `/setblock` and `/fill`. The destination must be in the current loaded volume. Travel to a more distant location first with `/tp`.

These are bounds for the stated operations. They do not prove an optimal generator, an optimal frame width or a globally optimal renderer. The finite command, packet, NBT and memory budgets still apply. Horizontal world borders, server permissions and native simulation limits remain in force.
