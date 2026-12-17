//! Prints what the overlay sees once a second for 15 s: switch to the game while it runs.
fn main() {
    for _ in 0..15 {
        println!(
            "game_window={:?} foreground={:?} game_is_foreground={} rect={:?} scale={}",
            sigil_overlay_win::game_window(),
            sigil_overlay_win::foreground_window(),
            sigil_overlay_win::is_game_foreground(),
            sigil_overlay_win::game_rect(),
            sigil_overlay_win::game_scale(),
        );
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}
