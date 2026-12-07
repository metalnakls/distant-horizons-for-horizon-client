fn distant_horizons_hud(game: &Game<'_>, batch: &mut HudBatch, corners: &mut Corners) {
    crate::game::distant_horizons_bridge::hud(game, batch, corners);
}
