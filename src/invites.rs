use crate::social::Invite;
use std::collections::HashSet;

#[derive(Default)]
pub struct InviteTracker {
    seen: HashSet<String>,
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
        let mut current = HashSet::new();
        let mut fresh = Vec::new();
        for item in items.iter().take(24) {
            if current.insert(item.id.clone()) && !first && !self.seen.contains(&item.id) {
                fresh.push(item.clone());
            }
        }
        self.seen = current;
        fresh
    }
}

/// System notifications are best effort. The in-launcher invite counter never depends on them.
#[cfg(feature = "desktop")]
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
    std::thread::spawn(move || {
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
        let _ = windows_toast(&body);
    });
}

#[cfg(all(feature = "desktop", target_os = "windows"))]
fn windows_toast(body: &str) -> windows::core::Result<()> {
    use windows::{
        Data::Xml::Dom::XmlDocument,
        UI::Notifications::{ToastNotification, ToastNotificationManager},
        Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
        core::HSTRING,
    };
    // This runs on a fresh worker thread, which owns its COM apartment.
    unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { RoUninitialize() };
        }
    }
    let _apartment = Apartment;
    let body = body
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let content = XmlDocument::new()?;
    content.LoadXml(&HSTRING::from(format!(
        "<toast><visual><binding template=\"ToastGeneric\"><text>Convite · Costa Livre 2</text><text>{body}</text></binding></visual></toast>"
    )))?;
    // Portable desktop build: preserve the system-registered app identity used
    // by the old toast implementation until the launcher has its own installer.
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(
        "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\WindowsPowerShell\\v1.0\\powershell.exe",
    ))?;
    notifier.Show(&ToastNotification::CreateToastNotification(&content)?)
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

    #[test]
    fn a_new_appearance_of_the_same_invite_is_not_suppressed() {
        let mut tracker = InviteTracker::default();
        assert!(tracker.observe("player", &[invitation("a")]).is_empty());
        assert!(tracker.observe("player", &[]).is_empty());
        assert_eq!(
            tracker
                .observe("player", &[invitation("a"), invitation("a")])
                .len(),
            1
        );
        assert!(tracker.observe("player", &[invitation("a")]).is_empty());
    }
}
