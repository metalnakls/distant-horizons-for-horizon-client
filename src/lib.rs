pub mod runtime;

use mod_api::{Hooks, Registrar, RegistrationContext, SettingSpec};
use runtime::{HorizontalQuality, Settings};

#[derive(Default)]
struct DistantHorizons;

#[mod_api::horizon_mod]
impl Hooks for DistantHorizons {
    fn register(&self, registrar: &mut dyn Registrar, _: &RegistrationContext) {
        let defaults = Settings::default();
        for setting in [
            SettingSpec::toggle("enabled", "distant_horizons.enabled", defaults.enabled),
            SettingSpec::choice(
                "distance",
                "distant_horizons.distance",
                runtime::DISTANCES.map(|chunks| format!("distant_horizons.distance.{chunks}")),
                defaults.distance,
            ),
            SettingSpec::choice(
                "quality",
                "distant_horizons.quality",
                HorizontalQuality::ALL.map(|quality| format!("distant_horizons.quality.{}", quality.name())),
                defaults.quality.index(),
            ),
            SettingSpec::toggle("generation", "distant_horizons.generation", defaults.generation),
            SettingSpec::toggle("cave_culling", "distant_horizons.cave_culling", defaults.cave_culling),
            SettingSpec::toggle("debug", "distant_horizons.debug", defaults.debug),
        ] {
            registrar
                .register_setting(setting)
                .expect("valid Distant Horizons setting");
        }
    }
}

/// Publish the live terrain provider only when Living Horizon is installed.
pub type GroundQuery = fn(&std::path::Path, &str, bool, i32, i32, f64, i32) -> Option<(u32, i32)>;
pub fn set_ground_query(query: Option<GroundQuery>) {
    #[cfg(feature = "living_horizon")]
    living_horizon::set_ground_query(query);
    #[cfg(not(feature = "living_horizon"))]
    let _ = query;
}

/// Publish exposed surfaces only when Living Horizon is installed.
pub type SurfaceQuery = fn(&std::path::Path, &str, bool, i32, i32) -> Option<(u32,i32,u16)>;
pub fn set_surface_query(query:Option<SurfaceQuery>) {
    #[cfg(feature = "living_horizon")]
    living_horizon::set_surface_query(query);
    #[cfg(not(feature = "living_horizon"))]
    let _ = query;
}

/// Publish asynchronous sight checks only when Living Horizon is installed.
pub type SightJob = std::thread::JoinHandle<Vec<Option<bool>>>;
pub type SightQuery = fn(&std::path::Path,&str,bool,[f64;3],Vec<[f64;3]>,f64,f64)->Option<SightJob>;
pub fn set_sight_query(query:Option<SightQuery>) {
    #[cfg(feature = "living_horizon")]
    living_horizon::set_sight_query(query);
    #[cfg(not(feature = "living_horizon"))]
    let _ = query;
}

/// Publish exposed liquid surfaces only when Living Horizon is installed.
pub type WaterQuery = fn(&std::path::Path,&str,bool,i32,i32)->Option<(u32,i32)>;
pub fn set_water_query(query:Option<WaterQuery>) {
    #[cfg(feature = "living_horizon")]
    living_horizon::set_water_query(query);
    #[cfg(not(feature = "living_horizon"))]
    let _ = query;
}

/// Publish exposed water and its biome only when Living Horizon is installed.
pub type WaterBiomeQuery = fn(&std::path::Path,&str,bool,i32,i32)->Option<(u32,i32,u16)>;
pub fn set_water_biome_query(query:Option<WaterBiomeQuery>) {
    #[cfg(feature = "living_horizon")]
    living_horizon::set_water_biome_query(query);
    #[cfg(not(feature = "living_horizon"))]
    let _ = query;
}
