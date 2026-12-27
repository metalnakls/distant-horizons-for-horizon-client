// The Horizon adapter for the standalone Distant Horizons terrain engine.

use crate::game::Game;
use distant_horizons_for_horizon_client::runtime::{
    self as dh, BlockInfo, BlockTable, ChunkView, ColumnSampler, DetailPlan, Dir, FullDataSource, Host, Quad,
    RenderSettings, SampledRun, Settings,
    engine::{Engine, Near, WorkSettings},
    material, pos,
};
use horizon_assets::model::Direction;
use horizon_client::{
    chunk::{Chunk, HEIGHT, MIN_Y},
    lod::{Column, TileKey},
    mesher::{OPAQUE_LAYER, SectionMesh, TerrainVertex},
    streaming::{LodSampler, LodSource, WorkerContext},
};
use horizon_core::position::BlockPos;
use horizon_world::registry::BlockStateId;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Chunks put in the LODs per frame at most; the rest wait for later frames.
const CHUNKS_PER_FRAME: usize = 48;
/// How often loaded chunks are checked for new and changed ones.
const SCAN_EVERY: Duration = Duration::from_millis(250);
/// How often one chunk may be read again after it changed.
const REREAD_EVERY: Duration = Duration::from_secs(5);
/// The far-terrain upload budget per frame, as Horizon's own far terrain.
const UPLOAD_BUDGET: Duration = Duration::from_millis(2);

/// What `BlockInfo` Horizon's block facts give each state.
fn block_table(facts: &horizon_client::blocks::BlockFacts) -> BlockTable {
    let states = (0..facts.states.len())
        .map(|i| {
            let state = BlockStateId(i as u32);
            let f = facts.get(state);
            let name = f.name.strip_prefix("minecraft:").unwrap_or(&f.name);
            let air = facts.is_air(state);
            let water = matches!(name, "water" | "bubble_column");
            let liquid = water || name == "lava";
            let ice = name == "ice" || name == "frosted_ice";
            let see_through = water || ice || name.contains("glass") || name == "slime_block" || name == "honey_block";
            let material = if air {
                material::AIR
            } else if water {
                material::WATER
            } else if name == "lava" {
                material::LAVA
            } else if name == "snow" || name == "snow_block" || name == "powder_snow" {
                material::SNOW
            } else if name.ends_with("_leaves") {
                material::LEAVES
            } else if name.contains("sand") {
                material::SAND
            } else if name == "grass_block" {
                material::GRASS
            } else if f.emission > 0 {
                material::ILLUMINATED
            } else {
                material::UNKNOWN
            };
            // Leaves draw opaque far away, as Horizon's own far terrain does.
            let opaque = (f.solid_render || name.ends_with("_leaves")) && !see_through;
            BlockInfo {
                air,
                opacity: if air {
                    0
                } else if opaque {
                    16
                } else {
                    f.dampening.min(15)
                },
                // Chorus is thin, but a visible part of the far End.
                solid: !air && (f.full_collision || name.starts_with("chorus_")),
                liquid,
                material,
                alpha: if see_through { 0xA0 } else { 255 },
                snow_layer: name == "snow",
                ice,
            }
        })
        .collect();
    BlockTable { states }
}

/// The block states and biomes the section files were written with: files
/// from another set are made again.
fn fingerprint(facts: &horizon_client::blocks::BlockFacts) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for s in &facts.states {
        s.name.hash(&mut h);
    }
    h.finish()
}

/// A loaded chunk, read by `LodDataBuilder`.
struct LoadedChunk {
    chunk: Arc<Chunk>,
    air: u32,
}

impl ChunkView for LoadedChunk {
    fn chunk_x(&self) -> i32 {
        self.chunk.x
    }
    fn chunk_z(&self) -> i32 {
        self.chunk.z
    }
    fn min_build_height(&self) -> i32 {
        MIN_Y
    }
    fn max_build_height(&self) -> i32 {
        MIN_Y + HEIGHT
    }
    fn min_non_empty_height(&self) -> i32 {
        let air = self.air;
        let lowest = self.chunk.sections.iter().position(|s| !s.is_uniform(air));
        lowest.map_or(MIN_Y + HEIGHT, |s| MIN_Y + s as i32 * 16)
    }
    fn top(&self, x: i32, z: i32) -> i32 {
        let air = self.air;
        self.chunk
            .highest(air, |y| self.chunk.get(x, y, z) != air)
            .map_or(MIN_Y, |y| y + 1)
    }
    fn state(&self, x: i32, y: i32, z: i32) -> u32 {
        if (MIN_Y..MIN_Y + HEIGHT).contains(&y) {
            self.chunk.get(x, y, z)
        } else {
            self.air
        }
    }
    fn biome(&self, x: i32, y: i32, z: i32) -> u16 {
        self.chunk.biome(x, y, z)
    }
    fn light(&self, x: i32, y: i32, z: i32) -> (u8, u8) {
        let light = self.chunk.light(x, y, z);
        (light >> 4, light & 15)
    }
}

/// The local sampler accepts individual columns. The SDK's Java DH sampler
/// only accepts 16 by 16 grids, backed by one cached 64 by 64 server section.
struct Sampler {
    inner: Box<dyn LodSampler>,
    server: bool,
    section: i64,
    grids: Vec<Column>,
}

impl ColumnSampler for Sampler {
    fn begin(&mut self, section: i64) -> bool {
        if !self.server {
            return true;
        }
        self.section = section;
        self.grids.clear();
        let stride = pos::data_width(section);
        let (x, z) = (pos::min_corner_block_x(section), pos::min_corner_block_z(section));
        for dz in (0..pos::WIDTH).step_by(16) {
            for dx in (0..pos::WIDTH).step_by(16) {
                let grid = self.inner.grid(x + dx * stride, z + dz * stride, stride, 16);
                if grid.len() != 256 {
                    return false;
                }
                self.grids.extend(grid);
            }
        }
        true
    }

    fn column(&mut self, x: i32, z: i32, out: &mut Vec<SampledRun>) {
        let local;
        let column = if self.server {
            &self.grids[dh::grid_index(self.section, x, z)]
        } else {
            local = self.inner.column(x, z);
            &local
        };
        out.extend(column.spans.iter().map(|span| SampledRun {
            min: i32::from(span.min),
            max: i32::from(span.max),
            state: span.state.0,
            biome: span.biome,
            sky: ((span.light >> 4) & 15) as u8,
            block: ((span.light >> 12) & 15) as u8,
        }));
    }
}

#[derive(Clone, Copy)]
enum Tint {
    None,
    Grass,
    Foliage,
    Dry,
    Water,
    Constant(u32),
}

/// A face's sprite: the block model's face looking that way, as Horizon's
/// own far terrain picks it (`lod::mesh::Mesher::material`).
#[derive(Clone, Copy)]
struct Style {
    layer: u16,
    tint: Tint,
    translucent: bool,
}

struct HorizonHost {
    context: Arc<WorkerContext>,
    blocks: BlockTable,
    /// The world generator, once the game has one to give.
    source: Mutex<Option<Arc<dyn LodSource>>>,
    server: bool,
    styles: Mutex<HashMap<(u32, u8), [Option<Style>; 2]>>,
}

fn direction(dir: Dir) -> Direction {
    match dir {
        Dir::Down => Direction::Down,
        Dir::Up => Direction::Up,
        Dir::North => Direction::North,
        Dir::South => Direction::South,
        Dir::West => Direction::West,
        Dir::East => Direction::East,
    }
}

impl HorizonHost {
    fn styles(&self, state: u32, dir: Dir) -> [Option<Style>; 2] {
        let key = (state, dir as u8);
        if let Some(found) = self.styles.lock().unwrap().get(&key) {
            return *found;
        }
        let styles = self.resolve(state, direction(dir));
        self.styles.lock().unwrap().insert(key, styles);
        styles
    }
    fn resolve(&self, state: u32, direction: Direction) -> [Option<Style>; 2] {
        let assets = &self.context.assets;
        let render = &self.context.render;
        let name = assets
            .registry
            .state(BlockStateId(state))
            .map_or("", |s| s.name.as_str());
        let fluid = match name {
            "minecraft:water" | "minecraft:bubble_column" => Some(("block/water_still", true)),
            "minecraft:lava" => Some(("block/lava_still", false)),
            _ => None,
        };
        if let Some((sprite, water)) = fluid {
            let layer = render
                .sprite_layers
                .get(sprite)
                .or_else(|| render.sprite_layers.get(&format!("minecraft:{sprite}")))
                .copied()
                .unwrap_or(0) as u16;
            let tint = if water { Tint::Water } else { Tint::None };
            return [
                Some(Style {
                    layer,
                    tint,
                    translucent: water,
                }),
                None,
            ];
        }
        let leaves = name.ends_with("_leaves");
        let tint = match name.strip_prefix("minecraft:").unwrap_or(name) {
            "spruce_leaves" => Tint::Constant(0x61_9961),
            "birch_leaves" => Tint::Constant(0x80_A755),
            "leaf_litter" => Tint::Dry,
            _ if leaves => Tint::Foliage,
            _ => Tint::Grass,
        };
        let models = render
            .model_catalog
            .collect(BlockStateId(state), BlockPos::new(0, 0, 0))
            .ok();
        let mut matching = models
            .iter()
            .flatten()
            .flat_map(|(_, model)| &model.faces)
            .filter(|face| face.quad.facing == direction);
        let mut faces = [None; 2];
        for slot in &mut faces {
            let Some(face) = matching.next() else { break };
            *slot = Some(Style {
                layer: face.layer as u16 | if leaves || face.opaque { OPAQUE_LAYER } else { 0 },
                tint: if face.quad.tint_index >= 0 { tint } else { Tint::None },
                translucent: face.translucent && !leaves,
            });
            // Preserve opaque coverage on grass sides. The tinted overlay
            // still uses its own alpha and must not mask out the base.
            if name != "minecraft:grass_block" || matches!(direction, Direction::Up | Direction::Down) {
                break;
            }
        }
        // A model with no face this way (a plant): its first face, so the
        // far box still shows its colour.
        if faces[0].is_none()
            && let Some(face) = models.iter().flatten().flat_map(|(_, model)| &model.faces).next()
        {
            faces[0] = Some(Style {
                layer: face.layer as u16 | if leaves || face.opaque { OPAQUE_LAYER } else { 0 },
                tint: if face.quad.tint_index >= 0 { tint } else { Tint::None },
                translucent: face.translucent && !leaves,
            });
        }
        faces
    }
}

impl Host for HorizonHost {
    type Mesh = SectionMesh;

    fn blocks(&self) -> &BlockTable {
        &self.blocks
    }
    fn build_height(&self) -> (i32, i32) {
        (MIN_Y, MIN_Y + HEIGHT)
    }
    fn sampler(&self) -> Option<Box<dyn ColumnSampler>> {
        let source = self.source.lock().unwrap().clone()?;
        Some(Box::new(Sampler {
            inner: source.sampler(),
            server: self.server,
            section: 0,
            grids: Vec::new(),
        }))
    }
    fn mesh(&self, section: i64, source: &FullDataSource, quads: &[Quad], debug: bool) -> SectionMesh {
        let mut mesh = SectionMesh::default();
        let detail = usize::from(pos::detail_level(section) - pos::SECTION_MINIMUM_DETAIL_LEVEL);
        let debug_color = dh::DEBUG_DETAIL_LEVEL_COLORS[detail.min(dh::DEBUG_DETAIL_LEVEL_COLORS.len() - 1)];
        for q in quads {
            let (biome, state) = source.mapping.get(q.id);
            let info = self.context.biomes.get(biome);
            // Vanilla's directional shade (`ClientLevel.getShade`).
            let shade = match q.dir {
                Dir::Up => 1.0,
                Dir::Down => 0.5,
                Dir::North | Dir::South => 0.8,
                Dir::West | Dir::East => 0.6,
            };
            let light = u16::from(q.sky) << 4 | u16::from(q.block) << 12;
            for style in self.styles(state, q.dir).into_iter().flatten() {
                let rgb = if debug {
                    debug_color
                } else {
                    match style.tint {
                        Tint::None => 0xFF_FFFF,
                        Tint::Grass => info.grass,
                        Tint::Foliage => info.foliage,
                        Tint::Dry => info.dry_foliage,
                        Tint::Water => info.water,
                        Tint::Constant(c) => c,
                    }
                };
                let channel = |shift: u32| (((rgb >> shift) & 255) as f32 * shade) as u32;
                let color = channel(16) | channel(8) << 8 | channel(0) << 16 | 0xFF00_0000;
                let face = Face {
                    dir: q.dir,
                    plane: q.plane as f32,
                    layer: style.layer,
                    light,
                    color,
                    translucent: style.translucent || q.transparent,
                };
                emit(&mut mesh, face, [q.u0, q.v0, q.u1, q.v1].map(|v| v as f32));
            }
        }
        mesh.sort_solid_for_lod();
        mesh
    }
}

struct Face {
    dir: Dir,
    plane: f32,
    layer: u16,
    light: u16,
    color: u32,
    translucent: bool,
}

/// The widest face in blocks: its tiled UVs must stay within
/// `TerrainVertex::tiled`'s range (Horizon's `lod::mesh::MAX_FACE`).
const MAX_FACE: f32 = 1024.0;

fn emit(mesh: &mut SectionMesh, face: Face, [u0, v0, u1, v1]: [f32; 4]) {
    let mut u = u0;
    while u < u1 {
        let u_end = u1.min(u + MAX_FACE);
        let mut v = v0;
        while v < v1 {
            let v_end = v1.min(v + MAX_FACE);
            emit_quad(mesh, &face, [u, v, u_end, v_end]);
            v = v_end;
        }
        u = u_end;
    }
}

/// One quad as Horizon's far terrain writes them (`lod::mesh::emit_quad`):
/// the same corner order and winding, and block-tiled UVs counted from the
/// face's corner.
fn emit_quad(mesh: &mut SectionMesh, face: &Face, [u0, v0, u1, v1]: [f32; 4]) {
    let p = face.plane;
    let mut points = match face.dir {
        Dir::Up | Dir::Down => [[u0, p, v1], [u1, p, v1], [u1, p, v0], [u0, p, v0]],
        Dir::North | Dir::South => [[u0, v1, p], [u1, v1, p], [u1, v0, p], [u0, v0, p]],
        Dir::West | Dir::East => [[p, v1, u1], [p, v1, u0], [p, v0, u0], [p, v0, u1]],
    };
    if matches!(face.dir, Dir::Down | Dir::South | Dir::East) {
        points.reverse();
    }
    let uvs = points.map(|pos| match face.dir {
        Dir::Up | Dir::Down => [pos[0], -pos[2]],
        Dir::North | Dir::South => [pos[0], -pos[1]],
        Dir::West | Dir::East => [pos[2], -pos[1]],
    });
    let corner = [0, 1].map(|i| uvs.iter().map(|uv| uv[i]).fold(f32::INFINITY, f32::min).floor());
    let out = if face.translucent {
        &mut mesh.translucent
    } else {
        &mut mesh.solid
    };
    out.extend(points.into_iter().zip(uvs).map(|(pos, uv)| {
        TerrainVertex::tiled(
            pos,
            [uv[0] - corner[0], uv[1] - corner[1]],
            face.layer,
            face.color,
            face.light,
        )
    }));
}

/// A section's far-terrain tile: `TileKey` level `l` is `16 << l` blocks,
/// a section of detail `d` is `2^d`.
fn tile(section: i64) -> TileKey {
    TileKey {
        x: pos::x(section),
        z: pos::z(section),
        level: pos::detail_level(section) - 4,
    }
}

/// The world, dimension and connection a session is for.
#[derive(Clone, PartialEq)]
struct WorldKey {
    root: PathBuf,
    dimension: &'static str,
    remote: bool,
    server_distance: Option<u32>,
}

struct Session {
    key: WorldKey,
    /// Where the sections are kept; none: in memory.
    dir: Option<PathBuf>,
    last_generator: Instant,
    engine: Engine<HorizonHost>,
    /// Loaded chunks put in the LODs, and when.
    seen: HashMap<(i32, i32), Instant>,
    pending: Vec<(i32, i32)>,
    last_scan: Option<Instant>,
    near_revision: Option<u64>,
    loaded: HashSet<(i32, i32)>,
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
    /// The settings, read once and kept up to date by the settings page.
    static SETTINGS: RefCell<Option<Settings>> = const { RefCell::new(None) };
    /// The LOD render distance in chunks while a session runs, else 0.
    static RADIUS: std::cell::Cell<i32> = const { std::cell::Cell::new(0) };
}

fn settings(game: &Game<'_>) -> Settings {
    SETTINGS.with_borrow_mut(|s| *s.get_or_insert_with(|| Settings::read(|k| game.setting(dh::ID, k))))
}

fn set_settings(game: &Game<'_>, settings: Settings) {
    for (key, value) in settings.stored() {
        game.set_setting(dh::ID, key, &value);
    }
    SETTINGS.with_borrow_mut(|s| *s = Some(settings));
}

pub(super) fn invalidate_settings() {
    SETTINGS.set(None);
}

fn work_settings(game: &Game<'_>, settings: &Settings) -> WorkSettings {
    let dimension = game.dim.id();
    WorkSettings {
        render: RenderSettings {
            // `!levelWrapper.hasCeiling() && !isTheEnd()`.
            cave_culling: settings.cave_culling && dimension == "minecraft:overworld",
            cave_culling_height: 60,
            min_y: MIN_Y,
        },
        generation: settings.generation,
        debug: settings.debug,
    }
}

/// Only request server data when this mod owns the renderer and the server
/// has advertised DH. The SDK negotiates the level key and limits requests.
fn server_distance(game: &Game<'_>, settings: Settings) -> Option<u32> {
    if game.integrated.is_some() || !settings.generation {
        return None;
    }
    let remote = game.remote.as_ref()?;
    if remote.far_terrain.is_some() {
        return None;
    }
    remote.session.send_java_dh_terrain(&remote.level, settings.radius_chunks() as u32);
    remote.session.java_dh_distance(&remote.level)
}

fn generator(game: &Game<'_>, server: bool) -> Option<Arc<dyn LodSource>> {
    if server {
        let remote = game.remote.as_ref()?;
        return remote.session.java_dh_terrain(
            &remote.level,
            game.pack.assets.registry,
            game.res.biomes().index.clone(),
            game.world.layout().min_y(),
        );
    }
    match &game.integrated {
        Some(server) => server.call(|g| g.streaming.lod_source()),
        None if game.remote.is_none() => Some(game.streaming.lod_source()),
        None => None,
    }
}

fn start(game: &mut Game<'_>, key: WorldKey, settings: &Settings) -> Session {
    let facts = game.res.facts();
    let blocks = block_table(facts);
    let fingerprint = fingerprint(facts);
    let server = key.server_distance.is_some();
    let source = generator(game, server);
    // In single player the world's folder is the server's: the window's own
    // save folder is a placeholder.
    let root = match &game.integrated {
        Some(server) => server.call(|g| g.save.root.clone()),
        None if game.remote.is_none() => Some(key.root.clone()),
        None => None,
    };
    let dir = root.filter(|_| !key.remote).map(|root| {
        let dimension = key.dimension.strip_prefix("minecraft:").unwrap_or(key.dimension);
        root.join("data").join("DistantHorizons").join(dimension)
    });
    let host = HorizonHost {
        context: game.pack.context.clone(),
        blocks,
        source: Mutex::new(source),
        server,
        styles: Mutex::new(HashMap::new()),
    };
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let engine = Engine::new(
        host,
        dir.clone(),
        fingerprint,
        work_settings(game, settings),
        if server { 4 } else { dh::engine::worker_threads(cores) },
    );
    match &dir {
        Some(dir) => log::info!("Distant Horizons: started, keeping LODs in {}", dir.display()),
        None if server => log::info!("Distant Horizons: using server sections for {}", game.dim.id()),
        None => log::info!("Distant Horizons: started, keeping LODs in memory"),
    }
    Session {
        key,
        dir,
        engine,
        seen: HashMap::new(),
        last_generator: Instant::now(),
        pending: Vec::new(),
        last_scan: None,
        near_revision: None,
        loaded: HashSet::new(),
    }
}

#[derive(Clone, Copy, Default)]
enum ServerMode {
    #[default]
    Initial,
    Complete { distance: u32 },
    SyncOnly,
}

thread_local! {
    static SERVER_MODE: std::cell::Cell<ServerMode> = const { std::cell::Cell::new(ServerMode::Initial) };
}

pub(super) fn reset_server() {
    SERVER_MODE.set(ServerMode::Initial);
}

/// Negotiate only after the SDK has a matching DH offer and level key.
/// Both the built-in renderer and this mod read the same transport. A
/// server offering sync alone keeps that path if generation is unavailable.
fn server_preferences(game: &Game<'_>) {
    use horizon_protocol::packets::{custom_payload::CustomPayload, play::Serverbound};
    let Some(remote) = &game.remote else {
        reset_server();
        return;
    };
    if game.integrated.is_some() || remote.far_terrain.is_some() {
        return;
    }
    let limit = remote.session.java_dh_distance(&remote.level);
    let config = settings(game);
    let active = game.on(dh::ID) && config.enabled && config.generation;
    let distance = match game.java_dh_requested_distance() {
        0 => config.radius_chunks() as u32,
        other => other,
    };
    let (next, sync) = match SERVER_MODE.get() {
        ServerMode::Complete { .. } if !active => (ServerMode::Initial, true),
        ServerMode::Complete { .. } if limit.is_none() => (ServerMode::SyncOnly, true),
        ServerMode::Complete { distance: previous } if previous == distance => return,
        ServerMode::SyncOnly => return,
        _ if active && limit.is_some() => (ServerMode::Complete { distance }, false),
        _ => return,
    };
    SERVER_MODE.set(next);
    game.send(Serverbound::CustomPayload(CustomPayload {
        channel: "distant_horizons:msg".into(),
        data: dh::server_preferences(if sync { 2048 } else { distance }, sync),
    }));
}

/// Release the shared far-terrain renderer before Horizon starts using it.
pub(super) fn yield_to_builtin(game: &mut Game<'_>) {
    server_preferences(game);
    if game.lod_distance() > 0
        && let Some(session) = SESSION.take()
    {
        stop(game, session);
    }
}

/// End the session and release its queued and resident tiles.
fn stop(game: &mut Game<'_>, session: Session) {
    // Wake the network samplers before joining the workers. No new requests
    // are accepted for their epoch after cancellation.
    if session.key.server_distance.is_some() && let Some(remote) = &game.remote {
        remote.session.cancel_far_terrain();
    }
    // Both handoff paths take SESSION before calling stop. Only an actual
    // takeover of the running session should announce a pause.
    if game.lod_distance() > 0
        && game.on(dh::ID)
        && settings(game).enabled
        && game.title.is_none()
        && game.player.is_some()
        && game.renderer.is_some()
        && session.key.root == game.save.root
        && session.key.dimension == game.dim.id()
        && session.key.remote == (game.remote.is_some() && game.integrated.is_none())
    {
        game.native_chat("Distant Horizons is paused while Video Settings > LOD Distance is on.");
    }
    distant_horizons_for_horizon_client::set_ground_query(None);
    distant_horizons_for_horizon_client::set_surface_query(None);
    distant_horizons_for_horizon_client::set_water_query(None);
    distant_horizons_for_horizon_client::set_water_biome_query(None);
    distant_horizons_for_horizon_client::set_sight_query(None);
    if let Some(renderer) = &mut game.renderer {
        renderer.clear_lods();
    }
    drop(session);
    RADIUS.set(0);
}

/// A level-key or resource reload can invalidate the SDK sampler while the
/// dimension and the address remain unchanged.
pub(super) fn clear_remote(game: &mut Game<'_>) {
    if let Some(session) = SESSION.with_borrow_mut(|s| s.take_if(|s| s.key.remote)) {
        stop(game, session);
    }
}

fn query_ground(
    root: &std::path::Path,
    dimension: &str,
    remote: bool,
    x: i32,
    z: i32,
    y: f64,
    clearance: i32,
) -> Option<(u32, i32)> {
    SESSION.with_borrow(|slot| {
        let session = slot.as_ref()?;
        if session.key.root != root || session.key.dimension != dimension || session.key.remote != remote {
            return None;
        }
        session.engine.ground_candidate(x, z, y, clearance)
    })
}

fn query_surface(root:&std::path::Path,dimension:&str,remote:bool,x:i32,z:i32)->Option<(u32,i32,u16)> {
    SESSION.with_borrow(|slot| {let session=slot.as_ref()?;
        if session.key.root!=root || session.key.dimension!=dimension || session.key.remote!=remote {return None;}
        session.engine.exposed_surface(x,z)
    })
}

fn query_sight(root:&std::path::Path,dimension:&str,remote:bool,eye:[f64;3],targets:Vec<[f64;3]>,start:f64,margin:f64)->Option<distant_horizons_for_horizon_client::SightJob> {
    SESSION.with_borrow(|slot| {let session=slot.as_ref()?;
        if session.key.root!=root || session.key.dimension!=dimension || session.key.remote!=remote {return None;}
        session.engine.sight_batch(eye,targets,start,margin).ok()
    })
}

fn query_water(root:&std::path::Path,dimension:&str,remote:bool,x:i32,z:i32)->Option<(u32,i32)> {
    SESSION.with_borrow(|slot| {let session=slot.as_ref()?;
        if session.key.root!=root || session.key.dimension!=dimension || session.key.remote!=remote {return None;}
        session.engine.exposed_water(x,z)
    })
}

fn query_water_biome(root:&std::path::Path,dimension:&str,remote:bool,x:i32,z:i32)->Option<(u32,i32,u16)> {
    SESSION.with_borrow(|slot| {let session=slot.as_ref()?;
        if session.key.root!=root || session.key.dimension!=dimension || session.key.remote!=remote {return None;}
        session.engine.exposed_water_biome(x,z)
    })
}

pub(super) fn frame(game: &mut Game<'_>) {
    distant_horizons_for_horizon_client::set_ground_query(Some(query_ground));
    distant_horizons_for_horizon_client::set_surface_query(Some(query_surface));
    distant_horizons_for_horizon_client::set_water_query(Some(query_water));
    distant_horizons_for_horizon_client::set_water_biome_query(Some(query_water_biome));
    distant_horizons_for_horizon_client::set_sight_query(Some(query_sight));
    if !game.native_window() {
        return;
    }
    add_commands(game);
    let settings = settings(game);
    let in_world = game.renderer.is_some() && game.player.is_some() && game.title.is_none();
    // Horizon's own far terrain (Video Settings > LOD Distance) draws in the
    // same place: Distant Horizons waits while it is on.
    let builtin = game.lod_distance() > 0;
    let active = game.on(dh::ID) && settings.enabled && in_world && !builtin;
    let key = WorldKey {
        root: game.save.root.clone(),
        dimension: game.dim.id(),
        remote: game.remote.is_some() && game.integrated.is_none(),
        server_distance: if active { server_distance(game, settings) } else { None },
    };
    let radius = key.server_distance.map_or(settings.radius_chunks(), |limit| {
        limit.min(settings.radius_chunks() as u32) as i32
    });
    let mut session = SESSION.take();
    if let Some(s) = session.take_if(|s| !active || s.key != key) {
        stop(game, s);
    }
    if !active {
        return;
    }
    let mut session = session.unwrap_or_else(|| start(game, key, &settings));
    session.engine.set_settings(work_settings(game, &settings));
    RADIUS.set(radius);
    let host = session.engine.host();
    if settings.generation
        && !session.key.remote
        && host.source.lock().unwrap().is_none()
        && session.last_generator.elapsed() > Duration::from_secs(2)
    {
        session.last_generator = Instant::now();
        *host.source.lock().unwrap() = generator(game, false);
    }
    scan_chunks(game, &mut session);
    let Some(player) = game.native_player() else {
        SESSION.set(Some(session));
        return;
    };
    // A packet can arrive many frames before its mesh reaches the GPU.
    // Leave the DH column visible up to the same publication point as Horizon.
    let renderer = game.renderer.as_ref().unwrap();
    let revision = renderer.lod_detail_revision();
    if session.near_revision != Some(revision) {
        session.near_revision = Some(revision);
        session.loaded = renderer.lod_detail_columns().collect();
    }
    let near = Near {
        center: game.streaming.center,
        radius: game.streaming.radius,
        loaded: session.loaded.clone(),
    };
    let plan = DetailPlan::new(settings.quality, radius);
    let (meshes, removed) = session.engine.update([player.x, player.z], plan, near);
    if let Some(renderer) = &mut game.renderer {
        let mut tiles = Vec::with_capacity(meshes.len());
        let mut gone: Vec<TileKey> = removed.into_iter().map(tile).collect();
        for m in meshes {
            match m.mesh {
                Some(mesh) => tiles.push((tile(m.section), mesh)),
                None => gone.push(tile(m.section)),
            }
        }
        renderer.queue_lods(tiles, gone, None);
        renderer.upload_lods(UPLOAD_BUDGET);
    }
    SESSION.set(Some(session));
}

/// New and changed loaded chunks into the LODs, a few a frame.
fn scan_chunks(game: &mut Game<'_>, session: &mut Session) {
    let now = Instant::now();
    if session.pending.is_empty() && session.last_scan.is_none_or(|at| now - at >= SCAN_EVERY) {
        session.last_scan = Some(now);
        let chunks = &game.world.chunks;
        session.seen.retain(|k, _| chunks.contains_key(k));
        for (&key, chunk) in chunks.iter() {
            // Light must be in: the LODs keep each run's light.
            if !chunk.lit {
                continue;
            }
            let changed = match session.seen.get(&key) {
                None => true,
                // Read again when its blocks changed (the game remeshes
                // them), at most every few seconds. Its data's address also
                // moves with light updates alone: not a reason.
                Some(&at) => {
                    now - at >= REREAD_EVERY
                        && (0..chunk.sections.len() as i32)
                            .any(|sy| game.world.dirty_sections.contains(&(key.0, sy, key.1)))
                }
            };
            if changed {
                session.seen.insert(key, now);
                session.pending.push(key);
            }
        }
        // Nearest first.
        let (cx, cz) = game.streaming.center;
        session
            .pending
            .sort_unstable_by_key(|&(x, z)| std::cmp::Reverse((x - cx).pow(2) + (z - cz).pow(2)));
    }
    let air = game.res.facts().air.0;
    for _ in 0..CHUNKS_PER_FRAME {
        let Some(key) = session.pending.pop() else { break };
        if let Some(chunk) = game.world.chunks.get(&key) {
            session.engine.add_chunk(Box::new(LoadedChunk {
                chunk: chunk.clone(),
                air,
            }));
        }
    }
}

/// `terrain_distance` as the renderer uses it: far enough for the LODs
/// while a session runs.
pub(super) fn terrain_distance(value: i32) -> i32 {
    value.max(RADIUS.get())
}

/// `/dh` in the command tree the chat completes with (`Remote::chat_tree`,
/// the server's tree once it has sent one, in single player too: the window
/// joins its own server). The game builds that tree again when the server
/// sends a new one, and `/dh` goes back into it then.
fn add_commands(game: &mut Game<'_>) {
    if !game.on(dh::ID) {
        return;
    }
    let Some(remote) = &mut game.remote else { return };
    let Some(tree) = with_commands(&remote.chat_tree) else {
        return;
    };
    remote.chat_tree = tree;
}

/// `tree` with `/dh` and its words (`distant_horizons::COMMANDS`), for the
/// chat's completion; the mod runs them before the tree is asked
/// (`native_command`). Unchanged when it has them already.
pub(super) fn with_commands(tree: &horizon_client::command::Dispatcher) -> Option<horizon_client::command::Dispatcher> {
    use horizon_client::command::MOD_COMMAND;
    if tree.find("dh").is_some() {
        return None;
    }
    let mut d = tree.clone();
    let root = d.literal(0, "dh");
    d.executes(root, MOD_COMMAND);
    for &(word, values) in dh::COMMANDS {
        let node = d.literal(root, word);
        if values.is_empty() {
            d.executes(node, MOD_COMMAND);
        }
        for value in values {
            let leaf = d.literal(node, value);
            d.executes(leaf, MOD_COMMAND);
        }
    }
    Some(d)
}

/// `/dh`: the status, or a setting changed.
pub(super) fn command(game: &mut Game<'_>, command: &str) -> bool {
    let mut words = command.split_whitespace();
    if !matches!(words.next(), Some("dh" | "distanthorizons")) {
        return false;
    }
    let args: Vec<&str> = words.collect();
    let mut settings = settings(game);
    let reply = match args.as_slice() {
        [] | ["status"] => {
            let session = SESSION.with_borrow(|s| {
                s.as_ref().map(|s| {
                    let generator = s.engine.host().source.lock().unwrap().is_some();
                    (s.engine.stats(), generator, s.dir.clone(), s.key.server_distance)
                })
            });
            match session {
                Some((s, generator, dir, server)) => format!(
                    "Distant Horizons {}: {} of {} sections drawn ({} faces), {} jobs queued, {} in memory, {} generated, {} chunks read; generator {}; near {} chunks around {:?}; LODs {}",
                    dh::VERSION,
                    s.shown,
                    s.wanted,
                    s.quads,
                    s.queued,
                    s.loaded,
                    s.generated,
                    s.chunks,
                    if server.is_some() { "server" } else if generator { "on" } else { "none" },
                    game.streaming.radius,
                    game.streaming.center,
                    if dir.is_some() {
                        "saved in the world"
                    } else {
                        "in memory"
                    },
                ),
                None => format!("Distant Horizons {}: not running here", dh::VERSION),
            }
        }
        ["save"] => {
            SESSION.with_borrow(|s| s.as_ref().map(|s| s.engine.save()));
            "Distant Horizons: saved".to_owned()
        }
        ["clear"] => {
            SESSION.with_borrow_mut(|s| s.as_mut().map(|s| s.engine.wipe()));
            "Distant Horizons: LODs cleared; they are made again".to_owned()
        }
        _ => match settings.command(&args) {
            Some(reply) => {
                set_settings(game, settings);
                reply
            }
            None => format!(
                "/dh [{}]",
                dh::COMMANDS
                    .iter()
                    .map(|(w, v)| if v.is_empty() {
                        (*w).to_owned()
                    } else {
                        format!("{w} {}", v.join("|"))
                    })
                    .collect::<Vec<_>>()
                    .join(" | ")
            ),
        },
    };
    game.native_chat(&reply);
    true
}

/// The debug box: shown with the debug detail colours.
pub(super) fn hud(
    game: &Game<'_>,
    batch: &mut horizon_client::hud::HudBatch,
    corners: &mut horizon_client::extras_hud::Corners,
) {
    use horizon_client::extras::Corner;
    if !game.on(dh::ID) || !settings(game).debug || !game.native_corner_shown(Corner::BottomLeft) {
        return;
    }
    let Some(s) = SESSION.with_borrow(|s| s.as_ref().map(|s| s.engine.stats())) else {
        return;
    };
    let lines = [
        format!("DH {}: {}/{} sections", dh::VERSION, s.shown, s.wanted),
        format!("{} queued, {} generated, {} chunks", s.queued, s.generated, s.chunks),
    ];
    let w = lines
        .iter()
        .map(|l| game.native_text_width(batch, l))
        .fold(0.0, f32::max)
        + 4.0;
    let h = 10.0 * lines.len() as f32 + 2.0;
    let (x, y) = corners.place(Corner::BottomLeft, w, h);
    game.native_fill(batch, [x, y, w, h], 0x7800_0000);
    for (i, line) in lines.iter().enumerate() {
        game.native_text(batch, line, [x + 2.0, y + 2.0 + 10.0 * i as f32], 0xE0E0E0, true);
    }
}
