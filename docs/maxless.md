# Horizon Maxless

Maxless is an opt-in Overworld type for this fork. A high or deep position is an address, never a request to generate the terrain between spawn and the player.

## Playing

Choose **Singleplayer → Create New World → World → World Type → Maxless**. Leave **Floor** and **Ceiling** on **Unlimited** to travel in both directions, or click either to choose a bedrock boundary. **Sky spacing** sets the distance in blocks between island belts. Smaller values bring islands closer. The seed determines the starting meadow, coastline, underground galleries and the shape of each archipelago. **Structures** controls the ruins. The Nether and End keep their native generation.

The world list labels a Maxless save beside its game mode. Re-creating one retains its generation choices. The second terrain recipe adds coastal coves, arches, overhangs, hanging gardens of glow berries and limestone chambers. This is a separate generation type. It does not change existing standard worlds. During development the generator version and data format changed. Old test saves are intentionally rejected to prevent silent changes to unexplored terrain beside saved edits.

A direct launch with prepared 26.3 resources can also create a world.

```powershell
.\horizon-client.exe --resources <resources> --game-dir <folder> --world Maxless --maxless --creative
```

Optional creation flags are `--maxless-spacing 256`, `--maxless-floor -1024` and `--maxless-ceiling 4096`. Omit both boundaries for unrestricted travel. Spacing accepts 128 to 4096. Bedrock caps must leave the starting region from 0 through 128 available. Change the world name to try a different recipe. Reopen an existing Maxless world by name without supplying the flags again.

Press **F3** to see global altitude. For numbers longer than 68 whole digits the panel retains the ends and shows the number of hidden digits in brackets. When a teleport or block edit would fill chat with a long coordinate, its shortened Y value appears in green. Click it to copy the exact number. **F3+C** copies a teleport command with the whole coordinate. A particularly long command may exceed the game's chat input limit. With cheats enabled, `/gamemode spectator` enables safe exploration inside solid rock. Try `/tp @s 0.5 -9223372036854775808.25 0.5` or `/tp @s 0.5 18446744073709551616.125 0.5`. Decimal fractions remain local to the addressed block. The world may contain stone or open air at an arbitrary destination. Find suitable ground before returning to survival.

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

All players should use the same Maxless build. The server negotiates version 4 of `horizon:maxless_origin` with each client. The marker distinguishes a join, continuous travel, a jump and a change of frame while riding. It only travels from the server to the client. If both sides also support version 2 of `horizon:maxless_death`, the player's own distant Overworld death marker travels privately on login and respawn. The recovery compass can point to that block again when the player returns to its area. It has no reachable Overworld target while that block lies outside the current window. When the optional `horizon:maxless_reject_use` channel is available, a four-byte prediction number identifies a refused item action during travel. This lets a held shield retry after arrival without canceling a newer click. The server also corrects inventory predictions. Singleplayer runs its own integrated server. Opening a Maxless world to LAN uses the same vertical address protocol. Use a new world name for your first dedicated server. For the engine's direct dedicated mode, set these values in `server.properties` before creating the world.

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

Use `{}` for the default recipe. To create a bounded world the settings object can also contain `"floor":-1024` or `"ceiling":4096`. Omit a bound to leave that direction open. Decimal strings are accepted for very large bounds. A superflat generator settings object is not a Maxless recipe. Start with the standard Overworld dimension type. Maxless registers a 640-block vertical slice for local physics and rendering and supplies its own terrain provider. It rejects conflicting custom Overworld shapes. Maxless keeps each active window under one simulation owner, while generation and rendering can still use their worker threads.

## Why a sliding frame

Horizon 26.3 already uses immutable, shared, palette-compressed 16³ sections. Its block packets encode 12 Y bits. Its section arrays, collision queries, heightmaps, lighting and render jobs refer to a bounded local column. Merely increasing a build-height constant would eventually wrap the wire coordinate and allocate or traverse the intervening sections. A global `f64` would stop distinguishing adjacent integers beyond 2⁵³ and lose fractional movement earlier. See [Horizon world generation](https://github.com/horizon-rust/horizon/blob/752420147dae5543bc945ee0806405c4e0ebaa3a/docs/world-generation.md), [Horizon column representation](../crates/horizon-client-render/src/chunk.rs) and the [large-world precision analysis](https://docs.godotengine.org/en/stable/tutorials/physics/large_world_coordinates.html).

The address model is `global Y = origin + local Y`. The origin is an arbitrary precision signed integer divisible by 128. The integer global part never passes through a float. The local player retains a floating-point displacement inside a moving local volume from −192 through 447. At the movement thresholds the next origin is chosen by flooring (Y − 64) / 128 and multiplying by 128. The destination is in 64 through 191, leaving a guard on both sides. Hysteresis reduces back-and-forth changes when a player reverses direction. A distant jump takes one placement regardless of the number of intervening frames.

The 192-block preferred interval is [32, 224). While a solo player stays inside that interval, at least 224 blocks remain on either side. To keep a twelve-chunk (192-block) view and a sixteen-block mesh neighbor around that entire interval requires at least 192 + 2 × (192 + 16) = 608 blocks. The smallest multiple of our 128-block stride satisfying this target is 640. Longer views, several players in the same column, large mounts and delayed updates can still expose boundaries.

Each column spans five groups of eight sections. A one-stride move reuses the addresses of four groups. A slab is persisted under record kind, signed absolute bottom, chunk X and chunk Z. Block entities, scheduled ticks, POIs, entities and their passengers use the slab's coordinate system when restored into a different local frame. A saved all-air section is meaningful. It can represent a fully excavated volume. Only a missing slab may be regenerated. SQLite's [write-ahead log](https://www.sqlite.org/wal.html) and transactions protect a batch. The save barrier precedes a change in writer ownership. The player record captures its own frame together with its position. When a writer retires, the server also saves the matching players' inventories and origins. This protects against stopping after a completed transfer. Player files and terrain batches have separate commit points. An interruption in the middle of a save can still separate them.

A lodestone compass bound in a Maxless Overworld records the exact block address on the item. It can be passed to another player or stored in a barrel. The game only checks for a missing stone once the owning area is loaded. An old development build stored a local position with no origin, so rebind any compasses from those builds by using them on their lodestones again.

### Movement across a boundary

A one-step vertical move shares 512 of 640 blocks of height with the old view. The client can transfer confirmed sections and their render buffers in that overlap, discard stale jobs and continue moving while the server supplies fresh chunks. It clears unconfirmed data on a correction. Before waiting on disk the server tells the client to hold motion in the old view. A timeout prevents a lost update from freezing input indefinitely. For ordinary flight a small history of sent positions lets the client recognize a server position sampled before a slow save. The client still acknowledges the actual authoritative teleport. The server then validates subsequent movement. Explicit jumps, missing matches and large discrepancies use the new server position. For mounted crossings, a short grace period allows the replacement entity and seat to arrive.

The server checks outward from the players for up to 841 columns in a 14-chunk radius. That covers the 12-chunk view and two streaming rings for a solo player. All players in the primary frame share one 64 MiB allowance for retained section data. This keeps existing section references alive until a worker consumes them or the frame is dropped. Complex or heavily edited columns can exhaust the allowance before reaching the outside ring. It reuses the overlap only after the outgoing writer saves. Saved edits take priority over the generated base, including air. The server can still pause on a busy disk. A larger view, slow storage or many active players can make that pause visible.

## Players at different heights

The server chooses windows from absolute positions. The local player record and the exact origin travel together. Before a returning player is placed, their saved origin takes precedence over the cursor left by the last active player. A new player starts at the world spawn's origin. Close players share one simulation. Distant players can be at the same horizontal location and even the same local Y without sharing a column.

A block belongs to five possible windows. Sort players by absolute Y. Two consecutive players must either use the same origin or use increasing origins at least 640 apart. These constraints suffice because the windows are ordered. The first pass maximizes the minimum margin up to 224, preserving the solo movement thresholds. The second pass restricts choices to that minimum, then minimizes squared shortfalls below 64, the number of windows, the number outside the preferred band, changes from preferred origins and distance from center. The remaining costs are additive.

For a player let T be the largest aligned origin that contains their block. Candidate k is T − 128k. For consecutive players let the increase in T be 128g. A predecessor j and current candidate k are compatible exactly when g + j − k is zero or at least five. The first case has at most one predecessor. The second is a suffix of the previous choices, so storing one suffix minimum for each choice yields linear work per row. The two passes cost O(n × k) operations after sorting n players with k choices each. Big integer operations also depend on address width. The [independent complete-cover tests](../crates/horizon-client/src/maxless/placement.rs) compare this recurrence with a direct search on six-player fixtures.

Away from storage endpoints, where all five candidate origins are writable, the following bounds are sharp. A margin counts whole blocks between the foot block and the nearer edge. An optimum in the table is the guaranteed maximum minimum before applying the 224-block movement cap.

| Players | Margin guaranteed in the worst arrangement | Example Y values attaining the bound |
| ---: | ---: | --- |
| 1 | 256 | −192 |
| 2 | 128 | −192, 64 |
| 3 | 64 | −192, 0, 256 |
| 4 | 64 | −192, −128, 0, 256 |
| 5 | 0 | −192, −64, 64, 192, 320 |

Consider the five ways to tile the integer line with consecutive 640-block windows spaced in phase by 128. A player rules out at most ⌈2m / 128⌉ phases for margin m, since the forbidden boundary positions occupy 2m consecutive integers. If the total ruled out is less than five, a suitable tiling exists. This proves each positive guarantee above. Enumerating all 5ⁿ choices for each example, including nonuniform tilings, gives the matching upper bounds. A legal assignment always exists even at zero margin.

The planner computes these optima whenever players join, teleport, respawn or require a fresh layout. During ordinary multiplayer movement a complete live layout may be retained when the optimizer's minimum is at least 64 and below the solo target of 224. The current minimum must stay at least 64 and within 16 blocks of that optimum. This avoids repeatedly closing stationary players' inventories at a tie. For example, players at Y 80 and Y 447 favor one shared window by a single block. Moving the second player to 448 favors two writers by one block. A short reversal need not swap either player's world. If continued travel requires a move of several slabs, the client can still keep confirmed overlapping geometry.

This is a bound for a particular aligned layout with one writer per slab. Physics and visibility in distinct windows stop at their edges. More groups require more active chunks. When a player changes windows, blocks, entities and pending updates outside the new simulation persist on disk until their area is active again. An independently falling stack, orb, sand block, armor stand, mob or unoccupied vehicle waits at an unloaded edge with its motion intact. Free-flight projectiles sweep the loaded part of their path before waiting. The next window resumes the motion against actual terrain. An adjacent simulation does not take a second live copy of a waiting entity. Mounted players and tridents returning by Loyalty use their own movement rules.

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

A local algorithm cannot, for arbitrary overhead terrain, decide whether a ray remains empty all the way to positive infinity. Run the algorithm in a column containing only air. If it stops after finitely many samples, place one opaque block beyond the highest sampled point in a second world. The two observations agree but the true infinite ray differs. A conventional infinite-sky query needs extra information or constraints.

Maxless uses one sky per island belt. Direct sky sources sit at the midpoint between consecutive nominal belts, rounded down for odd spacing. The mainland shares the first belt's sky. Intrinsic direct sky ends at global Y = −256. Ordinary attenuation and block emission continue beyond that boundary. Saved overhead sections replace procedural ones up to the controlling source. A roof above a different sky belongs to that sky. Live changes from another player above take precedence over older stored sections. The lower client receives an updated skylight boundary even when both players occupy separate windows. The plane cuts off the search for direct sky. Indirect light can still travel across it. [Cubic Chunks' opacity segments](https://raw.githubusercontent.com/OpenCubicChunks/CubicChunks/MC_1.12/src/main/java/io/github/opencubicchunks/cubicchunks/core/world/ServerHeightMap.java) and [ScalableLux's discussion of source detection and propagation](https://raw.githubusercontent.com/RelativityMC/ScalableLux/ver/26.3.0/TECHNICAL_DETAILS.md) illustrate those separate problems.

When looking down from the mainland into a deeper window, the sunlight calculation can stop early. If the overhead neighbor contains the entire band Y −64 through −17, and no saved section intersects that band, the generator checks the actual block pairs within it. Every vertical ray must have a pair that blocks light traveling downwards. An unseen block above cannot reopen a blocked edge. In all other cases the ordinary overhead scan still runs with the saved sections. This can add work to an open cave, so the shortcut is useful when most columns are sealed.

## Bounds on work

Let C be the number of requested horizontal columns, S = 40 the active section count per column, B the byte length of the signed vertical address, and N the stored record count. Exactly representing one of M possible altitudes takes at least ⌈log₂ M⌉ bits. Arbitrary precision necessarily has some address cost. Slab keys use O(B) bytes. A directory organized as a B-tree takes a logarithmic number of page visits in N for a point lookup, with key comparison sensitive to B. The number of resident terrain section slots is C × S, plus bounded work queues, halos, and temporary handoff storage. The generator's lookahead depends on configured spacing. No term requires iterating from the destination back to zero. A completely specified dense block output has a lower bound proportional to the number of values written. Uniform and compressed sections can avoid materializing that output.

Command input accepts up to 4,096 digits in the whole part and 12 fractional digits. Chat, command blocks and individual transports have their own input lengths. The game works in integer coordinates independently of those input lengths. The control interface returns `player.origin_y` and `player.global_y` as decimal strings, while `player.position`, block probes and low-level mod APIs remain local to the currently resident world. Use absolute integer Y in player commands such as `/setblock` and `/fill`. The control fields `player.window_min_y` and `player.window_height` describe the active local interval. The `player.recovery_target` value is the local block of the last reachable Overworld death, or null. The destination of a block edit must be in the loaded volume. Travel to a more distant location first with `/tp`.

For the two independent endpoints of a view direction, the engine subtracts the signed origins before converting to a floating-point angle. This makes `/tp @s 0.5 1000 0.5 facing 1.5 104 0.5` look down toward Y 104, even though both positions can have the same local number. Ordinary block commands still require a resident destination.

For a one-stride change at constant X/Z, the intersection of the old and new columns contains 32 of the 40 section addresses. No algorithm that knows only the previous column can retrieve the other eight from it. Two saves can disagree arbitrarily in any newly exposed section while matching the previous 40. All eight new addresses therefore need a source of information, such as generation rules, storage or a cache. When a full overlap is available, the generator reuses those 32 and requests just the entering eight. A retained, edited slab still comes from storage. This proves the bound on address reuse for this layout, without claiming that every implementation must run eight dense generation passes.

For the address interval from −H through H there are 2H+1 choices. A fixed-size representation that can distinguish them all needs at least ⌈log₂(2H+1)⌉ bits. The database uses minimal signed two's-complement byte strings for the absolute slab key. Over that interval the largest such key is within one byte of the counting bound. The 128 possible offsets within a slab are already implicit in the block layout. This bound concerns distinguishing addresses, excluding database pages, indexing and record contents. It does not suggest that one finite computer can store infinitely many edits.

### Storage and transmission limits

The terrain address uses arbitrary-precision arithmetic. The encoder keeps ordinary addresses as decimal text and accepts up to 8,192 whole digits in that representation. On a carry beyond that range, the save tag becomes a signed byte array and the origin packet sets its high bit to identify the same [signed big-endian representation](https://docs.rs/num-bigint/latest/num_bigint/struct.BigInt.html#method.to_signed_bytes_be). Each value has one canonical encoding in the version 4 channel. Readers reject nonminimal bytes, invalid signs, misaligned frames and oversized payloads. There is no numeric ceiling or bedrock floor in the default terrain recipe.

There is a finite per-message allocation budget. The largest Maxless payload is 8,194 bytes. The owner-only death message contains a two-byte length, three four-byte block coordinates and two independently sized signed addresses. With this format the largest equal allowance for the two addresses is ⌊(8194 − 14) / 2⌋ = 4,090 bytes each. Both can simultaneously use every byte. A value in that budget can have up to **9,850 decimal digits**. A live origin also has to leave room for the whole 640-block interval, including return points. Before handing a writer to another frame, the server checks that it can round-trip every such position. At capacity it reports an error instead of aliasing an address or publishing an unreadable save. This is a limit of this transport and save implementation. Larger or multi-part envelopes are possible with different admission and memory budgets.

Let H = 2³²⁷¹⁹. Signed addresses range from −H through H−1. For an aligned origin O to contain the entire active interval, O−192 must be at least −H and O+447 must be less than H. The first and last eligible origins are −H+256 and H−512. The [capacity test](../tools/maxless_e2e.py) initializes a closed test save one stride inward from each, then uses real movement, marker blocks and a restart.

For a valid frame request the server discards any candidate whose whole span would exceed the encoding budget **before** optimizing margins. A projected center may be outside while the requested block still fits the last available interval. In that case the final aligned frame remains usable. During keyboard travel across the format's endpoint, the game corrects the position back inside the writable interval. A teleport beyond it fails. Returning inward uses the usual movement thresholds.

There is always a legal assignment for an in-range player list on Windows x64. The complete address interval covered by writable frames has 2³²⁷¹³−1 slabs, each 128 blocks high. Even a list of 2⁶⁴−1 players marks at most that many distinct slabs. If every unoccupied run had at most seven slabs, the total could be at most n + 7(n+1) for n players, far smaller than the available interval. Pick a gap of at least eight empty slabs. Tile from the bottom on the left of the gap and from the top on the right. Each last occupied tile can extend by at most four slabs into the gap, so the two sets do not overlap. This proves existence of a cover, not a positive minimum margin at the endpoints.

To put this in scale, consider an ordinary start, absolute teleports with at most 4,096 whole digits and movement steps that change altitude by less than 10¹⁶ blocks each. This bound on a step covers the relative command parser's 2⁵³ local arithmetic limit and ordinary flight. Even after 10⁹⁸³³ such steps, the triangle inequality bounds the distance from zero by 10⁴⁰⁹⁶ + 10⁹⁸⁴⁹. This is less than half of H. The argument assumes no injected coordinates, edited files or external modification of the player. It explains the practical range while keeping the finite encoding limit explicit.

SQLite has its own [limits on row size and database capacity](https://www.sqlite.org/limits.html). A disk may run out of space much earlier. The world can only remember a finite number of player edits on any physical device.

These are bounds for the stated operations. They do not prove an optimal generator, an optimal frame width or a globally optimal renderer. The finite command, packet, NBT and memory budgets still apply. Horizontal world borders, server permissions and native simulation limits remain in force.

## Reproducing the checks

From the source root, use the workspace toolchain, prepared resources for the same 26.3 build and a fresh folder for test artifacts. The game tests create private profiles and control sockets. They need a working graphics driver for offscreen rendering. The visibility scenario reads the exported PNGs with Pillow.

```powershell
cargo build --locked --profile fast -p horizon-game -p horizon-ctl
$bins = 'target/fast'
$res = $env:HORIZON_TEST_RESOURCES
$out = Join-Path $env:TEMP ('maxless-' + [guid]::NewGuid())
cargo run --locked --profile fast -p horizon-client-lib --example maxless_bench -- $res 128
python tools/maxless_e2e.py --bins $bins --resources $res --out "$out/main" --mode maxless --gameplay
python tools/maxless_e2e.py --bins $bins --resources $res --out "$out/standard" --mode vanilla
python tools/maxless_recovery_e2e.py --bins $bins --resources $res --out "$out/recovery" --world "$out/main/game/saves/Test" --ordinary "$out/standard/game/saves/Test"
python tools/maxless_lan_e2e.py --bins $bins --resources $res --out "$out/lan" --scenario all --command-travel
python tools/maxless_lan_e2e.py --bins $bins --resources $res --out "$out/view" --scenario visibility --distance 12
```

When `CARGO_TARGET_DIR` is set, point `$bins` at its `fast` subdirectory. For command tests with multiple players, relative positions follow the executing source. Absolute coordinates are revalidated for that source after an `execute` redirect. A block argument outside the original parser's active window can fail before a redirect runs. Use a relative offset after `execute at` or travel to the destination first.

Use a new output directory for each additional scenario.

| Test driver | Option | What it exercises |
| --- | --- | --- |
| [Singleplayer](../tools/maxless_e2e.py) | `--mode construction` | Two 2,048-block shafts at opposite extremes, including a complete excavated slab after a restart |
| Singleplayer | `--mode carry` | Synthetic starting origin one stride inside the 8,192-digit text boundary, then keyboard travel, marker reads and real restarts at both signs |
| Singleplayer | `--mode capacity` | Enter the last encodable frame in each direction, reject an out-of-range jump, keep flying outward, reverse, reload and return to the preceding frame |
| Singleplayer | `--mode pillars` | Hold jump and use to build a sixteen-block pillar in Survival near each of ±2²⁰⁷, then verify every block after reloading |
| Singleplayer | `--mode facing` | Facing a distant point and a point one block away at huge altitudes |
| Singleplayer | `--mode lodestone` | Hand binding, storage and reloading in a barrel, and an unrelated decoy stone |
| Singleplayer | `--mode release` | Raising and releasing a shield, equipping armor and predicting a drop during a deliberately delayed transfer |
| Singleplayer | `--mode edges` | A ruin cut through its foundation, then falling objects, a platform just outside the window, a restart and collection |
| Singleplayer | `--mode drop-travel` | Throw a diamond in Survival, restart, follow it down 1,760 blocks near 2²⁰⁷, collect it and restart again |
| Singleplayer | `--mode vehicles` | Dropped chest boat and chest minecart with 46 diamonds, a rising cart and a full restart |
| Singleplayer | `--mode motion` or `--mode survival` | Continuous fall, mounted flight, survival mining, fall damage and ladder movement |
| Singleplayer | `--mode bounded` | Optional bedrock, collision, direct and relative edits |
| Singleplayer | `--mode cruise` or `--mode stall` | Continuous keyboard travel or movement during a temporary writer lock |
| Singleplayer | `--mode expedition --distance 8` | Long uninterrupted keyboard legs at maximum spectator wheel speed, then an exact return to check a marker |
| Singleplayer | `--mode checkpoint` | Stops only disposable child processes after an inventory handoff and verifies both sides on restart |
| [Multiplayer](../tools/maxless_lan_e2e.py) | `--scenario tower` or `--scenario stability` | Four writers, a shared inventory, split and rejoin |
| Multiplayer | `--scenario lighting`, `portals` or `redirects` | Live overhead edits, dimension travel or command ownership |
| [Dedicated](../tools/maxless_server_e2e.py) | `--address-digits 4096` | Loopback permission checks, natural decimal carry and full process restart |

The dedicated test additionally requires the owner to accept the Minecraft EULA and explicitly pass `--agree-eula`. It records that agreement only in the test server's temporary folder. Use test worlds only with the recovery and interruption scenarios. The main game does not enable the control socket by default.
