fn distant_horizons_command(game: &mut Game<'_>, command: &str, ran: &mut bool) {
    if !*ran && game.on(distant_horizons_for_horizon_client::runtime::ID) && game.native_window() {
        *ran = crate::game::distant_horizons_bridge::command(game, command);
    }
}
