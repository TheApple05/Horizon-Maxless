# Horizon Maxless

Maxless is an opt-in Overworld type for this fork. A high or deep position is an address, never a request to generate the terrain between spawn and the player.

## Playing

Choose **Singleplayer → Create New World → World → World Type → Maxless**. Leave **Floor** and **Ceiling** on **Unlimited** to travel both ways. Click a setting for a preset, or choose **Edit…** to type exact whole heights. A blank bound leaves that direction open. The floor must be at or below 0, and the ceiling at or above 128. The bounds themselves are bedrock. **Sky spacing** accepts 128 through 4096 blocks, including values between the presets. Smaller values bring island belts closer together. **Structures** controls the ruins and strongholds. The Nether and End keep their native generation.

The world list labels a Maxless save beside its game mode. Re-creating one retains its generation choices. The seed determines the starting meadow, coastline, underground galleries and the shape of each archipelago. Explore coves, arches, overhangs, hanging gardens of glow berries and limestone chambers. Generator version 4 includes exposed lava springs with supported banks and underground End portal rooms. Start a fresh world. Ordinary saves keep their own generator.

A direct launch with prepared 26.3 resources can also create a world.

```powershell
.\horizon-client.exe --resources <resources> --game-dir <folder> --world Maxless --maxless --creative
```

Optional creation flags are `--maxless-spacing 256`, `--maxless-floor -1024` and `--maxless-ceiling 4096`. Omit both boundaries for unrestricted travel. Spacing accepts 128 to 4096. Bedrock caps must leave the starting region from 0 through 128 available. Change the world name to try a different recipe. Reopen an existing Maxless world by name without supplying the flags again.

Press **F3** to see your global altitude. Long decimal coordinates show the leading and trailing digits and a count of the hidden digits in brackets. For very large coordinates near a power of two, F3 instead shows that power and your signed offset. For example, `-2^207+4.12500` is 4.125 blocks above the negative power. For an arbitrary wider address the sign and magnitude in bits come first. The number after `@` counts upward from the start of a 65,536-unit interval. The chunk line uses section units. Click a green, shortened height in a block or teleport message to copy it. **F3+C** copies a return command. Keep it together with the world name.

Open an empty chat box with **T**, then paste the complete command with **Ctrl+V**. If it exceeds the normal text box, Maxless shows the destination, orientation and a shortened height. **Enter** submits it once and **Esc** cancels. The special preview accepts only a literal self-teleport. Unrecognized long pastes cannot execute a clipped prefix. Visit the Maxless Overworld first in that session to enable the preview. Copied Overworld commands can bring you back from the Nether or End. At extreme heights a short address beginning with `#` refers to a location recorded in this save. Keep every character including the colon and digits after it.

### Short notation for large jumps

A literal self-teleport in a Maxless Overworld also accepts a power of two as Y. Try `/gamemode spectator`, then `/tp @s -393.5 #2^207+270.125 -338.5 117 14` on the tour seed. At the other extreme, `/tp @s -143.5 #-2^207-12 167.5 -78 15` uses the negative power and subtracts twelve blocks. Enter `/tp @s 0.5 90 0.5` to return above spawn.

Use `#2^N` or `#-2^N` and optionally add or subtract an offset. N is a whole number from 0 through 8,388,606. Offsets have a whole part from 0 through 65,535 and up to twelve digits after a decimal point. Write each integer without leading zeroes. Use absolute X and Z and the literal form `/tp @s X Y Z` with an optional pair of angles. The Overworld return wrapper shown below is also accepted. Other targets and arbitrary expressions are excluded.

This syntax is independent of the world’s saved return references. A successful jump repeats your signed expression in green. Click it to copy the same destination height. The server verifies the complete command, checks permission and applies any creator-selected bounds. Completion checks the short token without expanding it. A single shift constructs the exact integer when the command runs. At the largest exponent it takes one MiB. Gigantic jumps can be slow and add a new interval to the world database. Back up a world before extreme experiments.

For a quick test with commands enabled, enter `/gamemode spectator`, then `/tp @s 0.5 -9223372036854775808.25 0.5` or `/tp @s 0.5 18446744073709551616.125 0.5`. An arbitrary destination may contain rock or open air. Find solid ground before returning to Survival. To see distant terrain in singleplayer, raise **LOD Distance** in Video Settings. Try 32 chunks. This is optional and can take several seconds to fill.

In Survival, look for a natural lava pool within a few hundred blocks of spawn. Fill a bucket or use water to cast obsidian. With structures enabled, Eyes of Ender lead to the nearest of four mainland portal rooms. The rings use the ordinary twelve Eyes. On the tour seed the lava surface is centered at (88, 68, 184) and the nearest stronghold aisle starts at (440, 11, −420). The basin under the opening contains lava. Approach from the side. With commands enabled, `/locate structure minecraft:stronghold` offers a teleport to the aisle inside that room. `/locate biome` samples the live biome at your feet first, then checks loaded columns on a grid. It can miss small, distant or unloaded biomes.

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

The world ID, generator recipe, signed frame origin and seed travel in the Maxless series of `level.dat`. The block, entity and point-of-interest records are in `maxless/terrain.sqlite3`. Opening the database checks the ID, recipe, seed and data version. This catches a database accidentally copied from another world with the same seed.

**Back up the entire save folder with Horizon fully closed.** Include the database, any SQLite journals, all player files, level data and dimensions. Restore to a new name to test the copy. Never discard journals or replace a missing database with an empty file. A fresh database starts at version 7. A verified version 6 database with a matching generator upgrades on its first writer open. This checks the original prefix directory, adds a lookup index and supplies return hashes for the two possible exterior intervals without rewriting terrain pages. Page padding and sky probes could reach outside the old player range. If an earlier experimental upgrade omitted these two hashes, opening a writer reconstructs missing hashes only for those exact keys after checking the ID and CRC. The first new short power prefix promotes the database to version 8 in the same transaction. A reopened older prefix keeps its ID and raw bytes. Older readers refuse versions above their supported range. Keep a closed backup from before the upgrade. Other historical development formats and incompatible terrain recipes are rejected.

Player recovery checks the main record and its frame markers before using its position. If the main file is broken but `.dat_old` is valid, that copy can supply the player. Before overwriting the damaged main file, Horizon preserves the bad data under a fresh name. If neither existing record is usable, restore from backup. Files missing because this is a genuinely new player are handled separately. Live server imports also validate frame markers before touching the guest. A transfer from another active origin can omit the position and preserve the destination server’s current position.

Ordinary Anvil and Horizon native converters, directly opening the world with a Java client, and uploading the save to Realms cannot preserve the Maxless record layout. This build does not convert ordinary saves in place. The server owns vertical movement. Peers that lack the matching extension can see only local coordinates.

## Hosting

All players should use the same Maxless build. The server negotiates version 8 of `horizon:maxless_origin` with each client. The marker distinguishes a join, continuous travel, a jump and a change of frame while riding. It only travels from the server to the client. If both sides also support version 5 of `horizon:maxless_death`, the player's own distant Overworld death marker travels privately on login and respawn. The recovery compass can point to that block again when the player returns to its area. It has no reachable Overworld target while that block lies outside the current window. When the optional `horizon:maxless_reject_use` channel is available, a four-byte prediction number identifies a refused item action during travel. This lets a held shield retry after arrival without canceling a newer click. The server also corrects inventory predictions. Singleplayer runs its own integrated server. Opening a Maxless world to LAN uses the same vertical address protocol. On a dedicated server the world spawn's protected square extends through every Overworld window, including those occupied by other players. Use a new world name for your first dedicated server. For the engine's direct dedicated mode, set these values in `server.properties` before creating the world.

```properties
level-type=maxless:terrain
generator-settings={"spacing":512}
generate-structures=true
```

The client executable also runs as a dedicated server. Give the server a separate game directory with compatible resources. Replace the example paths before launching it. For a private same-machine test set `server-ip=127.0.0.1` in the file. The owner must read and accept the [Minecraft EULA](https://www.minecraft.net/en-us/eula) before operating a server.

```powershell
& '.\horizon-client.exe' --resources 'D:\Game\resources\26.3' --game-dir 'D:\Game\TestServer' --dedicated --nogui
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

The address model is `global Y = origin + local Y`. The origin is an arbitrary precision signed integer divisible by 16. The integer global part never passes through a float. The local player retains a floating-point displacement inside a moving local volume from −192 through 447. On an ordinary solo crossing the new origin is the old origin plus 128 × floor((local Y − 64) / 128). This preserves any section offset acquired during multiplayer. The destination is in 64 through 191, leaving a guard on both sides. Hysteresis reduces back-and-forth changes when a player reverses direction. A distant jump takes one placement regardless of the number of intervening frames.

The 192-block preferred interval is [32, 224). While a solo player stays inside that interval, at least 224 blocks remain on either side. To keep a twelve-chunk (192-block) view and a sixteen-block mesh neighbor around that entire interval requires at least 192 + 2 × (192 + 16) = 608 blocks. The smallest multiple of our 128-block stride satisfying this target is 640. Longer views, several players in the same column, large mounts and delayed updates can still expose boundaries.

A simulation owns forty native sections per horizontal column. The database packs eight sections per compressed record, keyed by kind, signed absolute bottom, chunk X and chunk Z. A normal 128-block stride retains the addresses of 32 sections. Each saved section retains its local index in the writing frame. Block entities, scheduled ticks, POIs, entities and passengers can then be projected into a different local frame without narrowing an absolute height. An all-air section is a meaningful edit. Only missing sections can be regenerated.

Eight sections are the largest uniform group aligning with both the default 128-block step and the 640-block view, since gcd(128,640) / 16 = 8. On the default alignment the window covers five records. A window offset by one to seven sections touches six records. In that case, only the two end records can be shared with another writer. Each record has an occupancy mask and a checksum covering the mask, address, type and data. On a partial update or deletion, the writer preserves the other owner's entries inside the same [SQLite immediate transaction](https://www.sqlite.org/lang_transaction.html). SQLite [serializes writers](https://www.sqlite.org/isolation.html). A second writer must read the committed result or encounter a busy database. No two windows own the same section. [The shared-record tests](../crates/horizon-client/src/maxless/storage/tests.rs) check both write orders, deletion, corruption and rollback.

SQLite's [write-ahead log](https://www.sqlite.org/wal.html) and transactions protect a batch. The save barrier precedes a change in writer ownership. The player record captures its own frame together with its position. When a writer retires, the server also saves the matching players' inventories and origins. This protects against stopping after a completed transfer. Player files and terrain batches have separate commit points. An interruption in the middle of a save can still separate them.

A lodestone compass bound in a Maxless Overworld records its block address on the item. Large anchors use an interval reference to keep the item small. The compass can pass to another player or be stored in a barrel. The game only checks for a missing stone once the owning area is loaded. Rebind compasses from early development builds that stored only a local position by using them on their lodestones again.

Map banner and frame records have an optional `horizon_maxless_y` field. This keeps a marker attached to its physical height when another block uses the same local position. A map is still a two-dimensional view, so two marks can appear on top of each other. Use the banner again at its actual location to toggle the marker. An older banner record with no altitude can be removed explicitly. Scanning another frame alone cannot prove that banner has disappeared.

A sleeping ender pearl has its own position, which may be far from its owner. When an anchor would require more than 4,090 signed bytes, the player file can instead hold a [world ID, interval reference and block offset](../crates/horizon-client/src/game/network/lan_ender_pearls/references.rs) with the fraction in the pearl's local position. A window touches at most two intervals. The game checks a matching interval against the current world once per batch of pearls. A missing, foreign or damaged reference stays dormant. The earlier decimal and binary pearl records can still be read.

### Movement across a boundary

A one-step vertical move shares 512 of 640 blocks of height with the old view. The client can transfer confirmed sections and their render buffers in that overlap, discard stale jobs and continue moving while the server supplies fresh chunks. It clears unconfirmed data on a correction. Before waiting on disk the server tells the client to hold motion in the old view. A timeout prevents a lost update from freezing input indefinitely. For ordinary flight a small history of sent positions lets the client recognize a server position sampled before a slow save. The client still acknowledges the actual authoritative teleport. The server then validates subsequent movement. Explicit jumps, missing matches and large discrepancies use the new server position. For mounted crossings, a short grace period allows the replacement entity and seat to arrive.

During an Elytra dive a tick can pass with no motion report, or just a zero-length confirmation. The server looks for a real displacement before it shortens accumulated fall distance for a level glide. Pulling up still works. A long dive is dangerous even if it crosses several windows.

The server checks outward from the players for up to 841 columns in a 14-chunk radius. That covers the 12-chunk view and two streaming rings for a solo player. All players in the primary frame share one 64 MiB allowance for retained section data. This keeps existing section references alive until a worker consumes them or the frame is dropped. Complex or heavily edited columns can exhaust the allowance before reaching the outside ring. It reuses the overlap only after the outgoing writer saves. Saved edits take priority over the generated base, including air. The server can still pause on a busy disk. A larger view, slow storage or many active players can make that pause visible.

### Updates when a section returns

A support block or container on the next row can temporarily leave the loaded volume. [Scheduled block ticks](../crates/horizon-world/src/level/tick.rs) for falling blocks, scaffolding, affected plants, corals and leaves can wait in the ordinary saved queue. Droppers, dispensers and crafters wait when facing that missing row. A dropper facing a loaded barrel beside it can continue running. Waiting preserves the due tick through a save. When the row returns, the game runs the tick only if the block type still matches. This protects the listed scheduled operations. It cannot run a circuit or machine through arbitrary unloaded areas.

A water elevator may be taller than every loaded column. Maxless checks the faces between sections when they join the simulation. If a source and a water block disagree about the current, the server queues a normal block tick for the upper one. Existing scheduled delays take precedence. This also lets a reversed or removed source propagate upward. A missing support below the floor of the active window cannot drain the working part of a tube. A gap that never enters simulation can still interrupt a current.

There are 39 joins in a 40-section column, with 256 pairs of cells per join. A pair can produce at most one new tick on registration. The server skips faces where the palettes exclude both the source and the current. Every frame boundary lies on a section face. This checks all former boundaries now inside the active volume and leaves the two outer faces alone.

[Freezing the game clock](https://www.minecraft.net/en-us/article/minecraft-java-edition-1-20-3) permits players and their mounts to travel. Pending piston and other block events remain in the [logical Overworld queue](../crates/horizon-client/src/maxless/storage/events.rs) when a writer closes. They use the same physical keys and slots as terrain, keep insertion order and rejoin the block-event phase before newer events. The block must still match and the local area must be ready. A piston near either outer face waits until it has a section of clearance for its power and push checks. This queue lasts for the session. Restarting the server loses unprocessed block events as in ordinary Horizon. Scheduled block and fluid ticks and the moving-piston block entities have separate save records.

The [position translator](../crates/horizon-client/src/maxless/storage/slabs.rs) includes pending vibrations, sculk spread positions and flower targets of bees in active hives. It changes coordinates only where the record type defines a world-space location. Timings, velocity, attachments to other dimensions and unrelated item data retain their meanings.

### Looking above and below the simulation

Maxless keeps the ordinary horizontal far-terrain planner for the current frame. Every source is bound to its active owner. After a split or change of height, the client drops the old request stream. A cache indexed only by dimension and X/Z cannot distinguish two Maxless altitudes. A multiplayer server can supply its own distant surfaces only for the receiving player's frame.

An unpublished, single-viewer integrated world can also sample up to two more bands above and below the active frame. These are **read-only views**. They do not acquire gameplay tickets, create missing prefixes or run ticks. The sampler uses a read-only query against the active save, projecting saved blocks and air over the procedural recipe. It samples at 4, 8 or 16 blocks per point. Small or thin objects can disappear at that resolution. For each tile the mesher can coarsen further to stay within 4,096 quads. Coarse views lack the detail and interaction of full chunks. A missing frame, shutdown, unsupported source or exhausted budget can leave a visible gap. Opening to LAN retires the adjacent views.

The planner covers the open ball of radius min(LOD Distance, 64) × 16 around the camera. It rounds outward to cover a 64 × 32 × 64 camera cell. A third band beyond the active one begins at least 1,280 blocks from any point in the active volume, so cannot intersect this ball. The horizontal grids repeat every 256 blocks, giving four choices on each horizontal axis. There are 20 vertical cells in a frame. Testing all 4 × 4 × 20 × 64 × 2 = 40,960 combinations including both detail settings yields at most **502** target tiles. This bound is attained. The [planner tests](../crates/horizon-client-render/src/lod/vertical.rs) also check point coverage and a reduction case. One worker has at most four pending jobs. The bound covers a single target plan, excluding the horizontal planner, temporary meshes and the previous displayed scene.

For a continuous, confirmed solo shift the renderer can keep a single old view while replacement tiles arrive. The old camera is the new local camera plus the exact origin change. That adjustment also applies to the light and transparent surfaces. New and retained geometry keep separate occlusion slots. The view switches when both groups have been sampled, uploads have finished and the normal 600 ms fade has had time to complete. A six-second deadline, motion more than one horizontal chunk away from the original camera chunk, or an accumulated vertical shift over 256 blocks retires the old view. Another shift cannot extend its deadline. Views over 8,192 tiles or 128 MiB of resident vertex data cannot be retained. This allowance includes stand-ins but excludes arena slack, indices and the new scene. Jumps, speculative edits at transfer, split view, sharing, recording a render capture and world changes require fresh views.

A continuous solo flight reuses one [cleanup thread](../crates/horizon-client-render/src/lod/retirement.rs). The renderer signals both queues to stop, then offers the old terrain reader to a one-slot channel. The worker acknowledges only after the sampler and its outstanding jobs have released the reader. Until that acknowledgement arrives the next sampler cannot start. Polling the [acknowledgement](https://doc.rust-lang.org/std/sync/mpsc/struct.Receiver.html#method.try_recv) avoids a per-shift thread [join](https://doc.rust-lang.org/std/thread/struct.JoinHandle.html#method.join) and the associated thread-local cleanup. The worker sleeps between requests. World exit and resets wait for it to finish. An explicit jump, thread creation failure or shutdown can still stall.

[Geometry clipmaps](https://hhoppe.com/proj/geomclipmap/) and the [GPU Gems implementation](https://developer.nvidia.com/gpugems/gpugems2/part-i-geometric-complexity/chapter-2-terrain-rendering-using-gpu-based-geometry) reuse view-centered regular grids. A single elevation per horizontal sample cannot represent stacked islands and overhangs. Here each sample can hold several solid or liquid intervals. [Transvoxel](https://transvoxel.org/) addresses joins between smooth isosurfaces at different resolutions. Horizon already meshes discrete block faces, so Maxless uses its material and lighting pipeline. [Voxel Tools](https://voxel-tools.readthedocs.io/en/latest/api/VoxelLodTerrain/) separates distant and detailed terrain. [Cesium’s tile selection](https://cesium.com/learn/cesium-native/ref-doc/selection-algorithm-details.html) describes keeping renderable tiles while children load. Both suggested preserving the previous scene until a replacement is ready.

## Players at different heights

The server chooses windows from absolute positions. The local player record and the exact origin travel together. Before a returning player is placed, their saved origin takes precedence over the cursor left by the last active player. A new player starts at the world spawn's origin. Close players share one simulation. Distant players can be at the same horizontal location and even the same local Y without sharing a column.

A spectator watching a player can stay with them through a continuous change of window. The server waits for the client to receive the same player again before it restores the camera. Visibility, player identity and the watching connection must still match. A separate jump, a change of target or ending the watch takes precedence. A spectator following a real dimension change travels to the same destination, then regains their own camera. The server binds the new origin before the public dimension name goes out and sends the origin immediately after the respawn.

A block belongs to forty possible windows. Sort players by absolute Y. Two consecutive players must either use the same origin or use increasing origins at least 640 apart. These constraints suffice because the windows are ordered. The first pass maximizes the minimum margin up to 224, preserving the solo movement thresholds. The second pass restricts choices to that minimum, then minimizes squared shortfalls below 64, the number of windows, the number outside the preferred band, changes from preferred origins and distance from center. The remaining costs are additive.

For a player let T be the largest aligned origin that contains their block. Candidate k is T − 16k. For consecutive players let the increase in T be 16g. A predecessor j and current candidate k are compatible exactly when g + j − k is zero or at least forty. The first case has at most one predecessor. The second is a suffix of the previous choices, so storing one suffix minimum for each choice yields linear work per row. The two passes cost O(n × k) operations after sorting n players with k choices each. Big integer operations also depend on address width. The [independent complete-cover tests](../crates/horizon-client/src/maxless/placement.rs) compare this recurrence with a direct search on six-player fixtures.

A lone resident with no corrections, pending travel or reserved writers can choose directly. Outside the preferred band, the shift d = 128 × floor((y − 64) / 128) puts the local foot block y at 64 through 191. This reaches the cap and costs zero changes from the preferred position. Clipping d at the first or last writable origin either retains that property or uniquely maximizes the smaller clearance that remains possible. The [solo test](../crates/horizon-client/src/maxless/tests.rs) compares this choice with the full search.

Both routes return the chosen local foot blocks as well as their origins. In the general case a position Y has new local coordinate (Y − T) + 16k, available during backtracking. For continuous travel the difference between new and old local foot blocks is exactly the old origin minus the new one, even at a carry. This avoids forming another full-width difference. A teleport can cover any distance and still uses the destination's explicit address.

For ordinary movement the same first pass can certify a stationary layout without rebuilding every global position. It uses sorted origins, a local height and the exact gap between consecutive occupied writers. A gap of 3 × 640 or more keeps all candidates apart even after accounting for both local offsets. For small gaps the low 16 bits supply a possible difference. The [test](../crates/horizon-client/src/maxless/placement.rs) verifies the whole carry and all remaining high words before using a small result. The same calculation against the first and last writable origins excludes choices outside the save format.

A tightly packed group can force less than 64 blocks of clearance. In that case the server can still certify the exact winner without rebuilding global positions. For an occupant at local section j, candidate k shifts the current origin by 16(j−k). This determines every legal choice and its preference cost, including any clipping at an encoding endpoint. The second pass uses the same costs and tie order as a fresh assignment. At every row the current choice must have the preceding occupant's current choice as its winning predecessor. The last choice must also win the whole row. Tracing those links backwards proves that a fresh assignment would return the same origins. No cached answer survives player movement. A pending trip, an unplaced guest or a failed check always gets a fresh assignment.

### The best guaranteed clearance for this layout

Measure clearance in whole blocks between the foot block and the nearer edge, excluding the foot block itself. Assume all forty candidate origins fit the encoding. For n ≥ 1 players, the largest worst-case guarantee before the movement cap is **8 × floor(39 / n)** blocks. The planner targets at most 224 so ordinary travel keeps its reversal buffer.

| Players | Worst-case guarantee before the movement cap | Example Y coordinates |
| ---: | ---: | --- |
| 1 | 312 | 312 |
| 2 | 152 | 152, 472 |
| 3 | 104 | 104, 328, 552 |
| 4 | 72 | 72, 232, 392, 552 |
| 5 | 56 | 56, 184, 312, 440, 568 |
| 10 | 24 | 24 through 600 every 64 |
| 20 | 8 | 8 through 616 every 32 |
| 40 or more | 0 | 0 through 624 every 16, with any additional players |

**Lower bound.** Put r = floor(39 / n). There are forty ways to tile the entire integer line with contiguous 640-block windows whose boundaries occur on section edges. For clearance m = 8r, a player's disallowed boundaries lie in an interval of 2m = 16r consecutive integer positions. Exactly r multiples of 16 occur in such an interval. The n players together disallow at most nr ≤ 39 tilings. At least one tiling works.

**Matching upper bound.** Number the phases by their boundary positions 0,16,…,624 modulo 640. Group these forty positions into consecutive runs of r+1, with the last run possibly shorter. There are at most n runs because n(r+1) ≥ 40. For each run starting at b, place a player at b+8r. Each such player disallows all of that run's phases if we demand clearance 8r+1. Extra players can duplicate positions. No regular tiling meets the stronger demand.

The examples cover a span of at most 624 blocks. Even a nonuniform layout can therefore use at most two occupied windows. If two are used, close the gap by sliding the higher window toward the lower one. This increases the clearance below its occupants. The lowest player is at most 639−m blocks above the start of the lower window. The highest is at most 624 blocks farther up, so the new top at offset 1,279 cannot violate clearance m. Extending the resulting contiguous windows to a tiling gives the same contradiction. This establishes the upper bound even when gaps are allowed.

The original 128-aligned implementation forced one of five players at −192, −64, 64, 192 and 320 to a window edge. With sixteen-block alignment their optimal clearance is 63. A population dense enough to exhaust all forty phases can still force an edge. The guarantee concerns foot positions. It cannot ensure visibility of every other player, keep every mount inside, or simulate arbitrarily long machines.

The planner computes these optima whenever players join, teleport, respawn or require a fresh layout. During ordinary multiplayer movement a complete live layout may be retained when the optimizer's minimum is at least 64 and below the solo target of 224. The current minimum must stay within 16 blocks of the optimum, reach 64 and preserve the guarantee for that population. This avoids repeatedly closing stationary players' inventories at a tie. For example, players at Y 80 and Y 400 can share a window at a tie. Moving the second player to 401 gives two disjoint windows an advantage. A short reversal need not swap either player's world. If continued travel requires a move of several sections, the client can still keep confirmed overlapping geometry.

This is a bound for a particular aligned layout with one writer per section. Physics and visibility in distinct windows stop at their edges. More groups require more active chunks. When a player changes windows, blocks, entities and pending updates outside the new simulation persist on disk until their area is active again. An independently falling stack, orb, sand block, armor stand, mob or unoccupied vehicle waits at an unloaded edge with its motion intact. Free-flight projectiles sweep the loaded part of their path before waiting. The next window resumes the motion against actual terrain. An adjacent simulation does not take a second live copy of a waiting entity. Mounted players and tridents returning by Loyalty use their own movement rules. Attachment checks wait for the supporting blocks of item frames, paintings and cushions. A leashed mob or boat can keep its fence attachment when the supporting post temporarily leaves the window. Blocked downward water and lava flow can leave a pending fluid tick at the loaded edge.

A secondary window uses a temporary internal server level name. The allocator reuses small slot numbers and never interns a decimal altitude. Public player data and the client still use the Overworld name. Every departing writer drains before an incoming reader can overlap its sections. Raid records use their center's owning section. Window-specific tickets live below the save's `maxless/windows` directory.

The Overworld has a single sleep vote even when several writers are busy. Each player wakes next to their own bed when that location becomes available. Spectators are excluded. Nether portals use the entrance height to distinguish stacked gates. A shared vehicle uses a common return destination for its riders. When a respawn retires the old level, its final writes precede the player checkpoint for the new body and inventory.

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

### Reusing work across lattice rows

Horizon fixes the terrain recipe in the world save. To accelerate setup while preserving it, the [sampler](../crates/horizon-client/src/maxless/terrain/noise.rs) folds the sign and every magnitude word in the same order as the scalar version. Neighboring rows have consecutive magnitudes until zero or a carry. At most one transition in these short batches changes the shared high words of a large coordinate. A single carry or borrow can propagate through many words at that transition. Split there, seed each row from its own low word, then read each shared higher word once for all of those rows. Small coordinates use the scalar path. Power-of-two grids use an arithmetic shift and an unsigned low-bit mask. Other spacings use [floor division with remainder](https://docs.rs/num-integer/latest/num_integer/trait.Integer.html#method.div_mod_floor).

For a fixed word length and sign, changing any single free word changes the folded seed if the other words stay fixed. XOR by a constant, XOR with a right shift of the same word and multiplication by an odd integer are all permutations on 64-bit words. Each later step therefore preserves the difference. An exact scalar evaluator with no prior summary must inspect every free word in the worst case. This gives a linear lower bound on input reads for that hash. Batching can share the reads, but each row still advances its own chain. Changing several words can yield a collision.

## Daylight

A local algorithm cannot, for arbitrary overhead terrain, decide whether a ray remains empty all the way to positive infinity. Run the algorithm in a column containing only air. If it stops after finitely many samples, place one opaque block beyond the highest sampled point in a second world. The two observations agree but the true infinite ray differs. A conventional infinite-sky query needs extra information or constraints.

Maxless uses one sky per island belt. Direct sky sources sit at the midpoint between consecutive nominal belts, rounded down for odd spacing. The mainland shares the first belt's sky. Intrinsic direct sky ends at global Y = −256. Ordinary attenuation and block emission continue beyond that boundary. Saved overhead sections replace procedural ones up to the controlling source. A roof above a different sky belongs to that sky. Live changes from another player above take precedence over older stored sections. The lower client receives an updated skylight boundary even when both players occupy separate windows. The plane cuts off the search for direct sky. Indirect light can still travel across it. [Cubic Chunks' opacity segments](https://raw.githubusercontent.com/OpenCubicChunks/CubicChunks/MC_1.12/src/main/java/io/github/opencubicchunks/cubicchunks/core/world/ServerHeightMap.java) and [ScalableLux's discussion of source detection and propagation](https://raw.githubusercontent.com/RelativityMC/ScalableLux/ver/26.3.0/TECHNICAL_DETAILS.md) illustrate those separate problems.

When looking down from the mainland into a deeper window, the sunlight calculation can stop early. If the overhead neighbor contains the entire band Y −64 through −17, and no saved section intersects that band, the generator checks the actual block pairs within it. Every vertical ray must have a pair that blocks light traveling downwards. An unseen block above cannot reopen a blocked edge. In all other cases the ordinary overhead scan still runs with the saved sections. This can add work to an open cave, so the shortcut is useful when most columns are sealed.

### Biome edges and spawn heights

A stored biome cell is four blocks wide on each axis. To decide which of eight nearby cells controls an individual block, Horizon mixes their quart coordinates with the seed. The [biome lookup](../crates/horizon-core/src/biome.rs) adds the origin in quart units **only to the mix**. Both direct block queries and cached corner jitter use it. The mix uses wrapping integer sums and products and samples only bits 24 through 33, so retaining the low 34 quart bits is exact. Even when moving from millions of digits away, the answer is independent of the current window. The returned cell stays local for actual chunk access.

The [spawn rules](../crates/horizon-client/src/mobs/spawn_rules.rs) compare against global slime heights and sea level projected into the current window. Fish and other aquatic mobs keep their altitude bands. A sea many thousands of blocks away becomes a threshold beyond the loaded edge, with 64 blocks to spare for the rule offsets. Weather uses its own repeated cooling curve. Normal dimensions use unchanged coordinates.

### Weather in a moving world

The same block has the same snow line in every overlapping frame. The first sky uses absolute altitude for temperature. Each sky above it repeats that cooling curve relative to its own source. For example, the same meadow at Y 230 and Y 742 in a world with spacing 512 gets the same temperature adjustment. This keeps both rain and snow possible far above the mainland. Biome and block queries still address the local column. Weather layers of cloud repeat every 256 blocks from the dimension’s first cloud deck. The camera and the happy ghast use the same projection of those decks.

Rain and snow come from the same finite sky planes as direct daylight. A roof in another sky cannot block this one. A glass roof within this sky lets sunlight through and still stops rain, even if the roof is outside the active frame. The server samples the motion-blocking tag and fluids during the bounded overhead light scan. The first row of the Maxless above-world sky padding carries sunlight. The second row carries rain exposure. Only those two rows have a meaning there. A transparent roof can change the second row alone. The server checks snow, ice and cauldron contact separately for each exposed band during a precipitation tick. The ordinary Overworld retains Horizon’s own weather logic.

## Bounds on work

Let C be the number of requested horizontal columns, S = 40 the active section count per column, B the byte length of the signed vertical address, and N the stored record count. Exactly representing one of M possible altitudes takes at least ⌈log₂ M⌉ bits. Arbitrary precision necessarily has some address cost. Slab keys use O(B) bytes. A directory organized as a B-tree takes a logarithmic number of page visits in N for a point lookup, with key comparison sensitive to B. The number of resident terrain section slots is C × S, plus bounded work queues, halos, and temporary handoff storage. The generator's lookahead depends on configured spacing. No term requires iterating from the destination back to zero. A completely specified dense block output has a lower bound proportional to the number of values written. Uniform and compressed sections can avoid materializing that output.

Ordinary absolute coordinates accept up to 4,096 whole digits and 12 fractional digits. Input transports can be shorter. The return path accepts up to 32,511 whole digits in `/tp @s X Y Z` or `/execute in minecraft:overworld run tp @s X Y Z`, optionally followed by both angles. The complete command body has a 32,767-character limit. Server permissions still apply. The long preview never offers selectors, relative numbers, command composition or autocomplete.

The control interface gives `player.origin_y` and `player.global_y` as decimal strings up to 107,999 magnitude bits. Beyond that threshold the corresponding field is a compact reference. When the origin is compact, `player.origin_hex` supplies the entire exact signed integer in hexadecimal. Use `player.position` for the small local displacement. Block probes, low-level mod APIs and `player.recovery_target` use local positions. `player.window_min_y` and `player.window_height` describe the resident interval. A missing recovery target is null. Block edits require a loaded destination. Travel there before editing a distant location.

For block positions in `/fill` or `/setblock`, Tab completion can use a compact reference once a decimal takes more space. This also works at heights too small to need an entry in the return dictionary. Only the current frame can verify a block reference. The engine matches the signed high bytes, checks the unique offset in the 640-block interval and validates the configured bounds and execution context. Use the copied teleport command to travel. A block suggestion alone may have no corresponding entry in the world’s return dictionary.

For the two independent endpoints of a view direction, the engine subtracts the signed origins before converting to a floating-point angle. This makes `/tp @s 0.5 1000 0.5 facing 1.5 104 0.5` look down toward Y 104, even though both positions can have the same local number. Ordinary block commands still require a resident destination.

For a one-stride change at constant X/Z, the intersection of the old and new columns contains 32 of the 40 section addresses. No algorithm that knows only the previous column can retrieve the other eight from it. Two saves can disagree arbitrarily in any newly exposed section while matching the previous 40. All eight new addresses therefore need a source of information, such as generation rules, storage or a cache. When a full overlap is available, the generator reuses those 32 and requests just the entering eight. A retained, edited section still comes from storage. This proves the bound on address reuse for this layout, without claiming that every implementation must run eight dense generation passes.

For the signed interval from −H through H−1 there are 2H choices. A fixed-size representation that distinguishes them all needs at least ⌈log₂(2H)⌉ bits. For the H defined below that is exactly 8,388,608 bits. The database starts with a minimal signed two's-complement byte string for the absolute page address. The 128 offsets within a page are implicit in the block layout. Internal pages outside the player interval can use an extra sign byte. This bound distinguishes individual block heights and excludes indexing, checksums and record contents. One finite computer can remember only finitely many edits.

Up to 32 bytes, the database index uses that signed address directly. For longer addresses it keeps the prefix above the lowest 16 bits in a separate table and stores a 12-byte key for the page. The key has a double zero marker, a positive 64-bit prefix ID and the original two low bytes. Minimal signed bytes cannot start with two zeroes. Equality of two compact keys implies equality of both suffixes and both prefixes because the mapping is one to one. The mapping has a checksum over the ID and the prefix. Every page's checksum still uses the full signed address. The 64-bit ID counts stored prefixes, independent of the number of digits or the distance between them.

The page checksum has to match the original, even after the address is shortened. In CRC-32, for fixed length B, appending B bytes transforms the previous checksum by a linear shift followed by XOR with the checksum of those bytes. The [crc32fast combination API](https://docs.rs/crc32fast/latest/crc32fast/struct.Hasher.html#method.combine) supplies that transform for each of the 32 input basis bits. Four 256-entry tables assemble the result a byte at a time. [Maxless computes the tables](../crates/horizon-client/src/maxless/storage/address.rs) once per wide prefix in a window. A page then contributes its original address checksum in constant work, without rescanning the entire address for every X and Z. Inline keys keep the direct byte update. The implementation checks equivalence against direct concatenation across both signs and carries. CRC detects damage. It does not authenticate the data.

A first visit to a very wide address can add a small amount of metadata even in otherwise untouched air. All columns, entity records, saved ticks and viewers in that 65,536-block interval reuse one prefix. There are at most two prefixes per active interval including the overhead sky probes. For M stored wide pages in one interval with B signed bytes per height, the index holds O(B + M) address bytes. Repeating every full key would require O(B × M). Separate SQLite table and index pages keep large terrain payloads away from the key lookup. See the explanation of [clustered index tradeoffs](https://www.sqlite.org/withoutrowid.html) and [SQLite's overflow thresholds](https://www.sqlite.org/fileformat2.html#b_tree_pages).

### Short keys for extreme jumps

A trip near a high power of two leaves long runs of 00 or FF bytes in the directory. A megabyte-long prefix stored as a unique BLOB occupies space in both the table and its index. [The short representation](../crates/horizon-client/src/maxless/storage/sparse.rs) removes those runs only when it can recover the original bytes exactly. Let q = floor(Y / 65536). A raw directory key has at least 31 bytes. For a key of at least 4,096 bytes, take the low 13 as a signed integer d. If q − d is a signed power of two, store its sign bit, the 23-bit unsigned exponent in big-endian order and d in minimal signed bytes. Zero d is empty. Other keys stay raw.

The 3–16 byte codes have disjoint lengths from raw keys. For a fixed q the signed low 104 bits determine d uniquely. The remaining signed power determines the rest of the code. In reverse, a signed power ±2^e plus d has a minimal byte count of floor((e + b) / 8) + 1, where b is 1 when the base and d have the same negativity and 0 otherwise. In particular, +2^e−1 fits one fewer sign bit than +2^e. The decoder checks this length, its caller's width allowance and the entire tail before allocating. Page padding can use one byte more than a return address. Signed carries at both exterior intervals are covered in the tests.

[The directory](../crates/horizon-client/src/maxless/storage/address.rs) checks CRC and SHA-256 against the expanded key. Writers look up existing short and raw forms, then repeat the check with a write lock before assigning a new ID. Legacy raw rows never need rewriting. A registration interrupted before commit cannot leave a promoted version without its new row. The terrain page codec and the network protocol have separate version numbers.

### Storage and transmission limits

The recipe has no numeric top or bottom unless the creator supplies one. The representation must still round-trip on this system. The save tag stores up to 8,192 whole decimal digits as text. On a carry beyond that it switches to a minimal [signed big-endian byte array](https://docs.rs/num-bigint/latest/num_bigint/struct.BigInt.html#method.to_signed_bytes_be). The wire format packs aligned frame origins. Decoders reject redundant sign extension, malformed lengths and invalid windows. A compact command token contains the SHA-256 digest of the signed bytes above the lowest 16 bits and a decimal offset from 0 through 65535. Any fractional part counts upward from that block, even in a negative interval. A return lookup checks the saved prefix, ID binding and digest in this world before rebuilding the number. The unique index rejects duplicate digests. Digest collisions are still mathematically possible. The actual page key always distinguishes the full signed prefix.

**Transport.** A join or jump sends the complete [section address](../crates/horizon-client/src/maxless/wire.rs) and a four-byte sequence number. A join adds two bytes for the validated sky spacing. Continuous travel sends a 5-byte hold, then a 13-byte marker with the matching teleport ID, signed shift and expected origin checksum. This 18-byte total is independent of altitude and excludes outer framing. The receiver checks the current base and binds the update to the authoritative movement. A private death supplement has an independent address bound to the preceding join.

The low four bits of each origin are zero. Begin with minimal signed big-endian bytes. If there is more than one byte and the first is in −8 through 7, remove it and place its four bits in the low end. Leading 00 and ff only occur to correct the sign of the following byte. They can share code 15, since a following high bit of one requires 00 and a high bit of zero requires ff. Code zero means the number kept all its bytes. This is reversible and gives the byte width of O/16 without shifting an entire arbitrary-precision integer. Removing four low bits saves one byte exactly when the leading signed byte fits in four bits, subject to keeping at least one byte.

A longer message beginning with 00 and ending with four zero bits is free for a second form. It starts with that zero byte, then a sign and a 23-bit exponent e from 160 through 8,388,607, then a minimal signed displacement in 1–15 bytes. This represents O = ±2^e + d, with −2^119 ≤ d < 2^119 and d divisible by 16. The intervals are disjoint. The encoder reads both ends of the magnitude and checks every intervening word for the required zeroes or ones. It can emit the 5–19 bytes directly, even for a carry through a million bytes. The [decoder](../crates/horizon-client/src/maxless/wire.rs) rejects noncanonical forms, checks the exponent and displacement before expansion, and validates the entire window before the game applies the address. A small code can still cost a full MiB to materialize. The movement checksum covers the same canonical field at either end of the connection.

Each [custom payload](../crates/horizon-client/src/lan/hub/maxless/parts.rs) is at most 8,194 bytes. The first part of a multipart transfer carries the marker 0x80, total length and CRC32 in nine bytes. The remaining parts use one byte for 0x80 plus an index from 1 through 127. One assembly per connection grows with receipts. The receiver validates channel, order, remaining length and the 30-second deadline, then checks the complete checksum before exposing the message. A middle substitution with the expected index and length can remain undetected until completion. CRC32 checks transmission errors and does not establish who sent a packet.

**Address allocation.** In the older single-message layout, two independent full addresses and a 14-byte header had to fit one 8,194-byte payload. Each address had 4,090 bytes, up to 9,850 digits. The current limit comes from a separate defensive allocation policy. One player location and an independent death location each get half the engine’s 2 MiB network NBT quota for their signed values. This allows 1,048,576 bytes each, or as many as **2,525,223 decimal digits**. Either message fits at most 128 parts. This policy bounds individual values in untrusted traffic and saves. Temporary copies, other data and whole-file budgets still use additional resources. It is a chosen engineering limit, and can be changed with a review of the memory, disk and admission costs.

Let H = 2⁸³⁸⁸⁶⁰⁷. A signed value in this budget ranges from −H through H−1. A 640-block interval at origin O must satisfy O−192 ≥ −H and O+447 < H. The first and last eligible origins are −H+192 and H−448. Both are section-aligned. The union of the admissible intervals reaches every signed block from −H through H−1. An internal page can start at −H−64, and a light probe can reach above H−1. Such internal keys can require an additional sign byte. They do not extend the player range. The [edge tests](../crates/horizon-client/src/maxless/tests.rs) check both directions, the first disallowed values, multiple simultaneous placements and the way back toward zero.

For a valid frame request, the server excludes candidates whose full span would exceed the budget before optimizing margins. If the preferred center lies outside but the requested block still fits, the last aligned interval remains usable. Moving past an endpoint corrects the player back into the writable volume. A teleport beyond the range fails. A solo player standing at that edge needs no repeated search until they turn back or move outside the frame.

A legal assignment exists for any list of in-range players that can be represented on Windows x64. The interval contains 2⁸³⁸⁸⁶⁰⁴ consecutive native sections. Even 2⁶⁴−1 players can occupy at most that many distinct sections. If every unoccupied run had at most 77 sections, the total could be at most n + 77(n+1), far smaller than the interval. Pick a gap of at least 78 empty sections. Tile from the bottom on the left and from the top on the right. Each last occupied window can extend by at most 39 sections into the gap. The two sets cannot overlap. At the encoding endpoints a positive margin is impossible for some positions.

### Can ordinary travel ever reach the encoding boundary?

There is a stronger statement for fresh worlds. Under the following assumptions **the save runs out of new prefix IDs before travel can reach either signed endpoint**, regardless of how many ticks pass.

1. Start near zero. Let S contain the interval from −10^32511 to +10^32511 for decimal inputs. Add intervals extending 65,536 blocks either way from every permitted signed power ±2^n, 0 ≤ n ≤ 8,388,606. This includes negative fractional inputs rounded down.
2. Each new destination is in S, already recorded or less than 10^16 blocks in *either direction* from a position already reached. This covers keyboard travel, the 2⁵³ relative teleport limit and offsets within a stored interval. The statement concerns positions reached by opening the authoritative simulation. It excludes arbitrary imported records, injected positions, unvalidated extensions and any compound operation that violates this step bound.
3. The save uses this [append-only prefix table](../crates/horizon-client/src/maxless/storage/address.rs). It never resets, recycles or rewrites prefix IDs. Both a primary and a secondary [window open a store](../crates/horizon-client/src/game/world/world_loading.rs) before becoming active.

Measure distance to the nearest point in S. A movement of L blocks increases this distance by at most L, by the triangle inequality. Initially that distance is zero. The [writer](../crates/horizon-client/src/maxless/storage.rs) binds a page base at or below the first block of a wide window and the last block of that window. They are at most 751 blocks apart. The corresponding one or two intervals of length 65,536 cover every intermediate block. An address too short to require this binding is already in S.

On first registration, the *entire* new interval is within K = 10^16 + 2³² + 65,536 blocks of S or of an existing position. This allows for a full signed 32-bit local span including frame placement and probes, and for page alignment and the far end of the new interval. Thus each additional interval increases the largest distance reached by at most K < 2⁵⁴. Walking inside an existing interval cannot enlarge the set. With at most 2⁶³−1 positive IDs, induction bounds every such distance by less than 2¹¹⁷. Even 2^8388606 + 65,536 + 2¹¹⁷ is below H. This also covers movement toward zero between two far-apart anchors.

There is a tighter storage bound. Any interval extending outside S requires a 32-byte digest. It occurs both in the table and in the unique digest index, along with at least three bytes of prefix data. Each of these two cells has a two-byte pointer and at least one byte of payload length. This gives a deliberately low estimate of 73 bytes for each such interval, before the other index, headers and terrain. The [SQLite file format](https://www.sqlite.org/fileformat.html#b_tree_pages) and [page count limit](https://www.sqlite.org/limits.html#max_page_count) allow less than 2⁴⁸ logical bytes, including pages reached through a WAL. At most N = floor((2⁴⁸−1) / 73) = 3,855,821,598,776 such intervals fit. Therefore N × K < 2⁹⁵. Real storage can run out far earlier.

### What is the smallest worst-case full address?

The answer depends on how the world is populated. Count standalone byte strings across saves. The transport framing, displacement from an already agreed origin and any shared dictionary are outside this count.

**Fresh worlds.** Put D = 10^32511. The argument above covers every reachable block with one interval around zero and fewer than 2²⁵ intervals around signed powers. Enlarge the radius of each by 2¹¹⁸ for offsets, the end of the current window and rounding. This adds fewer than 2¹⁴⁵ block indices to 2D. A block therefore needs at most 108,001 fixed bits. A legal aligned origin needs at most 107,997 fixed bits, since the dense interval contributes at most 2D/16 + 1 aligned points before enlargement.

The bounds are tight. For each sign, choose a decimal magnitude strictly between 0 and D − 65,536. Limit its residue modulo 65,536 to 1,024 through 60,415 to leave room around the writer. There are 59,392 such residues per complete group. Each block is a legal individual teleport destination in a fresh save. Among the section-aligned magnitudes, each chosen signed O is an attainable origin. Place two stationary spectators at O+32 and O+223. Both can attain 224 blocks of clearance. To do so they must both be between local Y 32 and 223. Different disjoint windows would require at least 449 blocks of separation. Their actual difference is 191, so they must share exactly the origin O.

For blocks, twice the number of complete groups times 59,392 exceeds both 2^108000 and (256^13501 − 1)/255. For origins, divide the same count by 16. It exceeds both 2^107996 and (256^13500 − 1)/255. Thus even variable-length, independent, whole-byte fields need worst cases of **13,501 bytes per block height** and **13,500 bytes per origin**. These counts assume access to the long command route and an otherwise successful fresh save per chosen address. They do not require all addresses to coexist.

The origin codec achieves this bound. In the enlarged decimal interval, the signed quotient O/16 needs at most 13,500 bytes. Any longer encoding has to be near a signed power with e well above 160. The enlarged radius of 2¹¹⁸ fits in the signed 120-bit displacement. Its code takes at most 19 bytes. A standalone block coordinate could keep its low bits and use the impossible raw prefix 00 00 to signal the power form. The current protocol only needs the origin. Both join and death messages therefore require at most **two packets** in these fresh worlds, and one packet cannot express that many origins.

**Imported positions.** The count of aligned origins across the entire signed range is 2^8388604 − 39. Even counting variable lengths, a packet of at most 8,194 bytes offers fewer than 2^65553 strings. All sequences through 127 packets together offer fewer than 2^(127 × 65553 + 1) choices. That cannot cover the imported range. The implemented 128-part layout has room for 8,185 + 127 × 8,193 = 1,048,696 bytes of message data. Even the longest private supplement needs at most 1,048,597. This makes **128 packets** a tight upper bound with this payload limit, one independent full address per message and no side channel.

### How many bytes does a new prefix need?

Under those same assumptions, either a new directory prefix lies within the enlarged decimal interval, or it is within ceil((N × K + 65,536) / 65,536) < 2⁷⁹ high units of a signed power. In the second case even the worst displacement fits in ten signed bytes, giving at most **13 bytes** for a new short key. The 13-byte tail in the decoder also covers the larger ID-only bound and can represent other imported displacements. Raw keys below the 4,096-byte threshold keep their original encoding.

The enlarged decimal interval needs at most **13,499 bytes** for q. That worst case cannot be reduced even by a variable-length, standalone, injective key for every allowed decimal destination. Put m = floor((10^32511 − 1) / 65,536). Even after excluding more than the entire short range near zero, the 2m − 2^32776 remaining choices exceed (256^13499 − 1) / 255, the number of all possible byte strings of lengths 0 through 13,498. The ratio is greater than 1.1476. This is about all possible inputs across saves, independent of how many fit in one database.

For the signed-power code family, take the 134,002 choices of sign and exponent from 33,000 through 100,000. These powers are separated by much more than the entire tail range. The bases alone outnumber all strings through length two. Multiplying their count by 2^80 possible ten-byte displacements or 2^104 possible thirteen-byte displacements exceeds all strings through lengths 12 and 15 respectively. The code attains the corresponding worst-case minima of **3, 13 and 16 bytes** over those three specified sets. For each prefix q in these sets the literal block height 65,536q + 32,768 fits in 32,511 decimal digits. Each can therefore be reached separately by a single permitted decimal teleport. These minima exclude shared context, indexes, integrity data and other fields.

The endpoint tests start from synthetic player records outside the first two assumptions. They check how the game behaves when those assumptions do not apply.

SQLite has its own [limits on row size and database capacity](https://www.sqlite.org/limits.html). A disk may run out of space much earlier. The world can only remember a finite number of player edits on any physical device.

These are bounds for the stated operations. They do not prove an optimal generator, an optimal frame width or a globally optimal renderer. The finite command, packet, NBT and memory budgets still apply. Horizontal world borders, server permissions and native simulation limits remain in force.

## Reproducing the checks

The singleplayer driver renders at 1280 × 720 by default. Pass `--full-hd` for 1920 × 1080. Use the default for checks that compare specific pixels. The frozen machinery and support checks can run headless.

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

Use a new output directory for each additional scenario. For the optional damaged-prefix recovery test, run capacity first. Pass that closed capacity world as the recovery driver's `--wide` argument. All destructive fixtures use disposable copies.

| Test driver | Option | What it exercises |
| --- | --- | --- |
| [Singleplayer](../tools/maxless_e2e.py) | `--mode construction` | Two 2,048-block shafts at opposite extremes, including a complete excavated interval after a restart |
| Singleplayer | `--mode carry` | Synthetic starting origin one stride inside the 8,192-digit text boundary, then keyboard travel, marker reads and real restarts at both signs |
| Singleplayer | `--mode endpoints` | Disposable player anchors one step inside the actual allocation endpoints, movement, outside refusal, block recovery, return commands, a spawn opposite a distant death marker, and a full restart |
| Singleplayer | `--mode imports` | Two isolated, irregular 1 MiB addresses that require the full transport width. Test stepping, edited blocks, copied returns and an independent death marker across restarts |
| Singleplayer | `--mode capacity` | Fly at least 2,048 blocks through each former 4,090-byte endpoint. Inspect a 4,091-byte saved origin, restart, recover a marker and fly back across the old boundary |
| Singleplayer | `--mode pillars` | Hold jump and use to build a sixteen-block pillar in Survival near each of ±2²⁰⁷, then verify every block after reloading |
| [Interaction scenarios](../tools/maxless_interactions.py) | `--mode waterfall` or `--mode frame` | Falling water at a loaded edge or an item frame just below an unloaded support, then restart and return |
| Singleplayer | `--mode currents` | Two 873-block water columns, Survival ascent and descent, reversing and removing the sources, and two restarts |
| Singleplayer | `--mode circuits` | Frozen pistons, a delayed repeater, the same local position at an unrelated height, a step mid-movement and a restart |
| Singleplayer | `--mode supports` | A moving boundary between a dropper and chest, a horizontal control, scaffolding, falling sand and an actual support removal after reopening |
| Singleplayer | `--mode map` or `--mode nested` | Real banner marking and removal, or stored sculk, vibration and bee positions across two shifts and a restart |
| Singleplayer | `--mode revive-keep` or `--mode revive-drop` | Interrupt only the test process after a respawn and check the surviving inventory or dropped items |
| Singleplayer | `--mode eyes` or `--mode progression` | Survival throws from three altitudes or collecting lava, making obsidian, inserting twelve Eyes into a generated ring and entering the End after reopening |
| Singleplayer | `--mode biomes` or `--mode return-command` | Absolute biome coordinates, waypoints or exact fractional returns from both other dimensions |
| Singleplayer | `--mode biome-boundary` | Same biome on an edited quart boundary at three signed heights, before and after shifts in both directions |
| Singleplayer | `--mode crosshair` | Complete both corners of a fill with Tab on an actual block. Includes ±2³⁸⁰, 2³³⁰⁰⁸ and an ordinary coordinate |
| Singleplayer | `--mode powers` | Chat-entered signed powers and offsets at exponents 207 and 8,388,606, malformed inputs, marker edits and return after a restart |
| Singleplayer | `--mode exact-return` | In-game paste, cancel, F3+C, 20,400-digit multipart and both 32,511-digit input extremes with a restart and block checks. Uses an isolated test clipboard |
| Singleplayer | `--mode far-terrain` or `--mode vertical-view` | Distant tiles after flight or saved platforms 390 blocks above and below the player. Checks return visits, edits and opening to LAN |
| Singleplayer | `--mode far-flight` | Continuous ascent and descent with distant terrain enabled, replacement, a jump and sharing the world |
| Singleplayer | `--mode pearls` | Throw a pearl at a 10,020-digit altitude, hold it in stasis with commands, save, restart and let it land |
| Singleplayer | `--mode weather` or `--mode weather-belts` | Riptide in fixed snow and rain at Y 193 before and after a shift, a glass roof and a stone roof at 500, and a restart |
| Singleplayer | `--mode boosts` | Compare rocket-assisted Elytra flight in one window with ascent and dive through two distant windows |
| Singleplayer | `--mode dive` | Accumulated fall distance in a steep Elytra dive, and recovery on a real pull-up |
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
| Multiplayer | `--scenario gravity` | Five players on a tight layout, a real Survival floor, restart and shared edit |
| Multiplayer | `--scenario lighting`, `portals` or `redirects` | Live overhead edits, dimension travel or command ownership |
| Multiplayer | `--scenario sleep` | Sleep percentages with a player in a different interval, a bed changing frames and wake-up positions |
| Multiplayer | `--scenario spectators` | Three clients, a watched ascent and descent beyond 64 bits, a deliberate exit and a joint Nether return to a different occupied interval |
| Multiplayer | `--scenario portal-stack`, `portal-boat` or `portal-empty` | Stacked portal choices, a shared vehicle and a newly created exit |
| Multiplayer | `--scenario power-anchors` | Opposite one MiB origins, local tracking and death-marker isolation over loopback with a full restart |
| Multiplayer | `--scenario wide-anchors` or `--scenario far-terrain` | Separate huge signed positions, death and recovery, or the owner-specific far view |
| [Dedicated](../tools/maxless_server_e2e.py) | `--address-digits 4096` | Loopback permission checks, natural decimal carry and full process restart |
| Dedicated | `--protected-spawn` | Keep one player at spawn and check a second player's block edits inside and outside the protected square at three heights |
| Dedicated | `--far-terrain` | Negotiated 16-chunk distant terrain at widely separated heights and again after a restart |

The dedicated test additionally requires the owner to accept the Minecraft EULA and explicitly pass `--agree-eula`. It records that agreement only in the test server's temporary folder. Use test worlds only with the recovery and interruption scenarios. The main game does not enable the control socket by default.
