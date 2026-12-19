//! One notification from the first game and launcher catalog results.
use std::time::{Duration, Instant};
#[derive(Default)]
pub struct StartupUpdates {
    pending: bool,
    first_offer_at: Option<Instant>,
    game: Option<Option<u64>>,
    launcher: Option<Option<String>>,
}

impl StartupUpdates {
    pub fn new(online: bool) -> Self {
        Self { pending: online, ..Self::default() }
    }

    pub fn game(&mut self, asset: Option<u64>) {
        if self.pending && self.game.is_none() {
            if asset.is_some() && self.first_offer_at.is_none() { self.first_offer_at = Some(Instant::now()); }
            self.game = Some(asset);
        }
    }

    pub fn launcher(&mut self, version: Option<String>) {
        if self.pending && self.launcher.is_none() {
            if version.is_some() && self.first_offer_at.is_none() { self.first_offer_at = Some(Instant::now()); }
            self.launcher = Some(version);
        }
    }

    pub fn waiting_launcher(&self) -> bool {
        self.pending && self.launcher.is_none()
    }

    // Show a successful check even if the other source stalls. Its later
    // response still feeds normal update controls, but cannot reopen the prompt.
    pub fn settle(&mut self, now: Instant) -> bool {
        if !self.pending || (self.game.is_some() && self.launcher.is_some())
            || !self.first_offer_at.is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_secs(15))
        { return false; }
        self.game.get_or_insert(None);
        self.launcher.get_or_insert(None);
        true
    }

    pub fn ready(&self) -> Option<(Option<u64>, Option<&str>)> {
        if !self.pending { return None; }
        let game = self.game?;
        let launcher = self.launcher.as_ref()?.as_deref();
        (game.is_some() || launcher.is_some()).then_some((game, launcher))
    }

    pub fn holds_game(&self, asset: u64) -> bool {
        self.pending && self.game == Some(Some(asset))
    }

    pub fn take_game(&mut self) {
        self.game = Some(None);
        if self.ready().is_none() { self.dismiss(); }
    }

    pub fn take_launcher(&mut self) {
        self.launcher = Some(None);
        if self.ready().is_none() { self.dismiss(); }
    }

    pub fn dismiss(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_never_prompts_even_if_notified_later() {
        let mut startup = StartupUpdates::new(false);
        startup.game(Some(11));
        startup.launcher(Some("0.5.2".into()));
        assert!(startup.ready().is_none() && !startup.holds_game(11));
    }

    #[test]
    fn up_to_date_or_unavailable_does_not_offer_an_update() {
        let mut startup = StartupUpdates::new(true);
        startup.game(None);
        startup.launcher(None);
        assert!(startup.ready().is_none());
        // Even a later refresh belongs to the regular update flow, not startup.
        startup.game(Some(11));
        startup.launcher(Some("0.5.2".into()));
        assert!(startup.ready().is_none());
    }

    #[test]
    fn one_completed_offer_does_not_wait_forever_or_allow_a_second_notice() {
        let mut startup = StartupUpdates::new(true);
        startup.game(Some(11));
        let first = startup.first_offer_at.unwrap();
        assert!(!startup.settle(first + Duration::from_secs(14)));
        assert!(startup.settle(first + Duration::from_secs(15)));
        startup.launcher(Some("0.5.2".into()));
        assert_eq!(startup.ready(), Some((Some(11), None)));
    }

    #[test]
    fn selecting_one_offer_leaves_the_other_and_does_not_create_a_second_offer() {
        for game_first in [true, false] {
            let mut startup = StartupUpdates::new(true);
            startup.game(Some(11));
            startup.launcher(Some("0.5.2".into()));
            if game_first {
                startup.take_game();
                assert_eq!(startup.ready(), Some((None, Some("0.5.2"))));
                assert!(!startup.holds_game(11));
                startup.take_launcher();
            } else {
                startup.take_launcher();
                assert_eq!(startup.ready(), Some((Some(11), None)));
                assert!(startup.holds_game(11));
                startup.take_game();
            }
            startup.game(Some(12));
            startup.launcher(Some("0.5.3".into()));
            assert_eq!(startup.ready(), None);
            assert!(!startup.holds_game(11));
        }
    }

    #[test]
    fn first_results_join_even_when_returned_in_reverse_order() {
        for launcher_first in [false, true] {
            for game in [None, Some(11)] {
                for launcher in [None, Some("0.5.2")] {
                    let mut startup = StartupUpdates::new(true);
                    if launcher_first { startup.launcher(launcher.map(str::to_owned)); }
                    else { startup.game(game); }
                    assert!(startup.ready().is_none());
                    if launcher_first { startup.game(game); }
                    else { startup.launcher(launcher.map(str::to_owned)); }
                    assert_eq!(startup.ready(), (game.is_some() || launcher.is_some()).then_some((game, launcher)));
                    assert_eq!(startup.holds_game(11), game.is_some());
                    startup.dismiss();
                    startup.game(game);
                    startup.launcher(launcher.map(str::to_owned));
                    assert!(startup.ready().is_none() && !startup.holds_game(11));
                }
            }
        }
    }
}
