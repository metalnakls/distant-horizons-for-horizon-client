# Distant Horizons for Horizon Client

[Distant Horizons](https://gitlab.com/distant-horizons-team/distant-horizons)' level-of-detail terrain, ported to
Rust for the game client of [Horizon](https://github.com/horizon-rust/horizon), the Rust rewrite of Minecraft: Java
Edition 26.4.1. This native mod builds against Horizon's prebuilt SDK and uses
[horizon-mixins](https://github.com/horizon-rust/horizon-mixins) to connect the terrain engine to the client.

This checkout extends the experimental port of PR #6.

![Badlands and mesas reaching to mountains on the horizon, drawn by Distant Horizons for Horizon Client](docs/screenshots/badlands-horizon.jpg)

![A mesa valley with mountains beyond, far past the game's own render distance](docs/screenshots/mesa-mountains.jpg)

## What it does

The terrain bridge announces a pause only when built-in LOD displaces an active Distant Horizons session in that world.

The world past your render distance, drawn as Distant Horizons draws it:

- **Built from the chunks you visit.** Each loaded chunk becomes Distant Horizons' full data (columns of runs:
  block, biome, height, block and sky light), merged into its 64 x 64-block leaf section and propagated up a
  quadtree to sections 16,384 blocks wide, each level merging 2 x 2 columns into one.
- **Distant generation.** In single player and as a LAN host, sections you haven't visited are sampled from the
  world generator, one column per data point, at the section's own detail level. Visited chunks always replace
  generated data (generation steps, as in Distant Horizons).
- **Multiplayer.** With distant generation enabled the standalone renderer also reads server sections
  through the SDK's Java DH protocol 17 connection. It requests complete sections when the server
  allows generation. Sync-only servers can still share the terrain they have. On servers without
  DH the mod draws only chunks you have visited in this session.
- **Detail drops with distance** by Distant Horizons' rule: `log(distance / unit) / log(base)`, with its five
  horizontal-quality presets.
- **Kept on disk**, per world and dimension, in `<world>/data/DistantHorizons/<dimension>/`, so a world loads its
  LODs at once the next time. A server you join keeps them in memory only.
- **Meshing as Distant Horizons does**: each run a box; tops and bottoms culled against the runs above and below;
  side faces cut where the adjacent column covers them and lit by the light they face; coplanar faces merged;
  hidden runs culled; dark underground runs folded away (cave culling); snow colours the block under it.
- Drawn by Horizon's far-terrain renderer with each block's own texture (mipmaps give the averaged colour Distant
  Horizons computes for far terrain), tinted by biome; the game's own chunks are cut out of the LODs.

## Build and test

The game, Horizon SDK and mixin revisions are pinned in [horizon-mod.toml](horizon-mod.toml).

Build from this checkout with a compatible Horizon launcher and an isolated instance prepared for that nightly:

```sh
horizon-launcher native-build . --version <prepared-version> --instance <test-instance> --trust-native-code
```

Set `HORIZON_SDK_BASE=https://dl.playhorizon.dev` if you need the official SDK mirror. For a separate launcher
data tree, set `HORIZON_LAUNCHER_HOME` and `HORIZON_HOME` to test directories before preparing the base game.
The build selects the result in that test instance.

With the matching SDK source in `.horizon/sdk/api`, run `cargo test --locked` for the terrain core.
The October validation and tools describe the legacy bundle at the PR #6 base.

## Use it

Options > Mods > Distant Horizons > Settings:

| Button | Choices |
|---|---|
| Distant Horizons | On, off |
| LOD render distance | 64, 128, **256**, 512, 1024 chunks |
| Horizontal quality | Lowest, Low, **Medium**, High, Extreme |
| Distant generation | **On**, off |
| Cave culling | **On**, off |
| Debug detail colours | Off, on: each detail level its own colour, and a status box bottom left |

In chat, `/dh` shows the status; `/dh distance 512`, `/dh quality high`, `/dh generation off`, `/dh caves off`,
`/dh debug on`, `/dh on|off`, `/dh save` and `/dh clear` (forget the LODs; they are made again). Tab completes
them, as it does the game's own commands.

Set Video Settings > LOD Distance to Off to use the standalone renderer. Check `/dh` for
`generator server` on a compatible server. With LOD Distance on, Horizon draws the terrain instead.
It can use the same Java DH data. The standalone renderer waits and reports the change once.

## How it is made

| File | What it is |
|---|---|
| `src/runtime.rs` | Distant Horizons terrain generation, storage and meshing, independent of Horizon |
| `src/bridge.rs` | Chunk and generator adapters, render uploads and per-world session lifecycle |
| `src/lib.rs` | SDK entry point and the settings shown in Options > Mods |
| `horizon-mod.toml` and `src/mixins/` | SDK pins and the hooks that run the adapter |

What was ported, Java class by class:

| Distant Horizons | Here (`runtime.rs`) |
|---|---|
| `DhSectionPos` | `pos` (same bit layout) |
| `FullDataPointUtil` | `full_point` (same bit layout) |
| `FullDataPointIdMap` | `IdMap` |
| `FullDataSourceV2` (same-level update, 2 x 2 merge from children, down-sampling to children, id remapping) | `FullDataSource` |
| `FullDataOcclusionCuller` | `cull_hidden_data_points` |
| `LodDataBuilder.createFromChunk` | `create_from_chunk` |
| `WorldGenerationQueue` + a generator's LOD generation | `generate_missing`, the engine's `Section` jobs |
| `LodQuadTree` detail logic, `EDhApiHorizontalQuality` | `DetailPlan`, `HorizontalQuality` |
| `FullDataToRenderDataTransformer`, `RenderDataPointUtil` | `render_column`, `render_point` |
| `ColumnBox`, `LodQuadBuilder` merging | `build_quads`, `merge_quads` |
| `FullDataUpdatePropagatorV2`, `FullDataSourceProviderV2` | the engine's `Chunk` jobs and store |
| SQLite repository | `storage`: one zlib file per section |

Where it differs from Distant Horizons, and why:

- **Render colour bits hold the block's id**, not an averaged colour: Horizon draws far terrain with block textures,
  so the colour comes from the texture and the biome tint at draw time. Merging and culling compare the ids as
  Distant Horizons compares colours.
- **Far sections are generated at their own detail level**, and a 2 x 2 merge from children only overwrites a
  column when all four child columns have data, so one visited chunk never blanks the generated terrain around it.
- **Non-colliding blocks (grass, flowers) pass on only their light**, not their colour: with textures, their colour
  on the ground below would draw them as a carpet.
- **Section files instead of SQLite**, in the same layout; the file is keyed to Horizon's block registry and
  remade when it changes.
- Not ported (yet): Distant Horizons' own renderer and shaders (Horizon's draws the tiles), its networking and
  server-side generation, the API, beacons and clouds, its config screens (replaced by the settings page and `/dh`),
  and vertical-quality reduction.

## Compatibility

This build uses Horizon's far-terrain renderer and is pinned to the engine revision above.
The build is verified on Apple silicon. The October screenshots show the earlier port.
See [VALIDATION.md](VALIDATION.md) for the checks on each revision.

Ported from Distant Horizons at `bbf57309` (core `7548006a`).

## Credits

- **Distant Horizons**, by James Seibel and its contributors: everything this port knows about level of detail
  comes from their work. If you play Minecraft: Java Edition, use the real thing.
- **Horizon**, by Ludovic and its contributors, and **horizon-mixins**, by levzzz5154: the game, its far-terrain
  renderer, the native hook points and the tooling that make a mod like this possible.
- The port was made by Deniz Şahin together with **Claude** (Claude Opus 5.5, Anthropic's AI model), which read
  both codebases, wrote the Rust port, the Horizon bridge, the tests and the build tooling, and found and fixed its
  bugs with Deniz testing in the game. Thank you, Claude.

## License

LGPL-3.0, as Distant Horizons: [LICENSE](LICENSE) (with the GPL it builds on, [COPYING.GPL](COPYING.GPL)).
Distant Horizons is Copyright (C) 2020 James Seibel and its contributors. `tools/horizon.py` is adapted from
horizon-mods' native tools (MIT). This repository contains no Minecraft code, assets or data.
