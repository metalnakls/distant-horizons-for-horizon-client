fn distant_horizons_settings_changed(mod_id: &str) {
    if mod_id == distant_horizons_for_horizon_client::runtime::ID {
        crate::game::distant_horizons_bridge::invalidate_settings();
    }
}
