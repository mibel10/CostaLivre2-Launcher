use crate::social::Invite;
use std::{collections::VecDeque, thread};

#[derive(Default)]
pub struct InviteTracker {
    seen: VecDeque<String>,
    baseline: Option<String>,
}

impl InviteTracker {
    /// An initial snapshot (including after an account switch) is a baseline, not a new event.
    pub fn observe(&mut self, owner: &str, items: &[Invite]) -> Vec<Invite> {
        let first = self.baseline.as_deref() != Some(owner);
        if first {
            self.baseline = Some(owner.to_owned());
            self.seen.clear();
        }
        let mut fresh = Vec::new();
        for item in items.iter().take(24) {
            if self.seen.contains(&item.id) {
                continue;
            }
            if self.seen.len() >= 192 {
                self.seen.pop_front();
            }
            self.seen.push_back(item.id.clone());
            if !first {
                fresh.push(item.clone());
            }
        }
        fresh
    }
}

/// System notifications are best effort. The in-launcher invite counter never depends on them.
pub fn notify(new: Vec<Invite>) {
    if new.is_empty() {
        return;
    }
    let body = if new.len() == 1 {
        format!(
            "{} te convidou. Abre o jogo para ver o convite.",
            new[0].sender
        )
    } else {
        format!(
            "{} novos convites. Abre o jogo para ver os convites.",
            new.len()
        )
    };
    thread::spawn(move || {
        #[cfg(target_os = "linux")]
        let _ = notify_rust::Notification::new()
            .appname("Costa Livre 2 Launcher")
            .summary("Convite · Costa Livre 2")
            .body(
                &body
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;"),
            )
            .show();
        #[cfg(target_os = "windows")]
        let _ = winrt_notification::Toast::new(winrt_notification::Toast::POWERSHELL_APP_ID)
            .title("Convite · Costa Livre 2")
            .text1(&body)
            .show();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invitation(id: &str) -> Invite {
        Invite {
            id: id.into(),
            sender: "Amigo".into(),
            room: "Santa Luz".into(),
        }
    }
    #[test]
    fn baseline_and_account_switch_do_not_repeat_invites() {
        let mut tracker = InviteTracker::default();
        let a = invitation("a");
        let b = invitation("b");
        assert!(tracker.observe("one", &[a.clone()]).is_empty());
        assert_eq!(tracker.observe("one", &[a.clone(), b.clone()]).len(), 1);
        assert!(tracker.observe("one", &[a, b.clone()]).is_empty());
        assert!(tracker.observe("two", &[b]).is_empty());
    }
}
