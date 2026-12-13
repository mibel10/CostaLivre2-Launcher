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
        let _ = send_notification("Convite · Costa Livre 2", &body);
    });
}

#[cfg(feature = "desktop")]
pub fn test_notification() -> anyhow::Result<()> {
    send_notification("Costa Livre 2 Launcher", "Este é um teste de aviso de convite.")
}

#[cfg(feature = "desktop")]
fn send_notification(title: &str, body: &str) -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    notify_rust::Notification::new()
        .appname("Costa Livre 2 Launcher")
        .summary(title)
        .body(&escape_xml(body))
        .show()?;
    #[cfg(target_os = "windows")]
    windows_toast(title, body)?;
    Ok(())
}

#[cfg(feature = "desktop")]
fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(all(feature = "desktop", target_os = "windows"))]
const APP_ID: &str = "CostaLivre2.Launcher";

#[cfg(all(feature = "desktop", target_os = "windows"))]
pub fn set_desktop_identity() -> windows::core::Result<()> {
    use windows::{Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID, core::w};
    unsafe { SetCurrentProcessExplicitAppUserModelID(w!("CostaLivre2.Launcher")) }
}

/// Create/update our own per-user Start Menu shortcut, without using the identity of another app.
/// Desktop toast identity is resolved with the System.AppUserModel.ID of this shortcut:
/// https://learn.microsoft.com/windows/win32/shell/enable-desktop-toast-with-appusermodelid
#[cfg(all(feature = "desktop", target_os = "windows"))]
fn register_windows_shortcut() -> anyhow::Result<()> {
    use std::{ffi::OsString, mem::ManuallyDrop, os::windows::ffi::{OsStrExt, OsStringExt}, path::PathBuf};
    use windows::{
        Win32::{
            Foundation::PROPERTYKEY,
            System::{Com::{
                CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile,
                StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0},
            }, Variant::VT_LPWSTR},
            UI::Shell::{FOLDERID_Programs, IShellLinkW, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath,
                ShellLink, PropertiesSystem::IPropertyStore},
        },
        core::{GUID, Interface, PCWSTR, PWSTR, w},
    };
    const APP_ID_KEY: PROPERTYKEY =
        PROPERTYKEY { fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 5 };
    let programs = unsafe { SHGetKnownFolderPath(&FOLDERID_Programs, KNOWN_FOLDER_FLAG(0), None)? };
    let directory = unsafe { OsString::from_wide(programs.as_wide()) };
    unsafe { CoTaskMemFree(Some(programs.0.cast())) };
    let shortcut = PathBuf::from(directory).join("Costa Livre 2 Launcher.lnk");
    let exe = std::env::current_exe()?;
    let wide = |p: &std::path::Path| -> Vec<u16> {
        p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    };
    let mut app_id: Vec<u16> = APP_ID.encode_utf16().chain(std::iter::once(0)).collect();
    // SetValue copies property data. The variant only borrows app_id during SetValue;
    // do not call PropVariantClear on its non-COM-allocated pointer.
    let value = PROPVARIANT { Anonymous: PROPVARIANT_0 { Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
        vt: VT_LPWSTR, Anonymous: PROPVARIANT_0_0_0 { pwszVal: PWSTR(app_id.as_mut_ptr()) },
        ..Default::default()
    }) }};
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(PCWSTR(wide(&exe).as_ptr()))?;
        link.SetIconLocation(PCWSTR(wide(&exe).as_ptr()), 0)?;
        link.SetDescription(w!("Costa Livre 2 Launcher"))?;
        let store: IPropertyStore = link.cast()?;
        store.SetValue(&APP_ID_KEY, &value)?;
        store.Commit()?;
        link.cast::<IPersistFile>()?.Save(PCWSTR(wide(&shortcut).as_ptr()), true)?;
    }
    Ok(())
}

#[cfg(all(feature = "desktop", target_os = "windows"))]
fn windows_toast(title: &str, body: &str) -> anyhow::Result<()> {
    use windows::{
        Data::Xml::Dom::XmlDocument,
        UI::Notifications::{NotificationSetting, ToastNotification, ToastNotificationManager},
        Win32::System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize},
        core::HSTRING,
    };
    // This runs on a fresh worker thread, which owns its COM apartment and shortcut COM objects.
    unsafe { RoInitialize(RO_INIT_SINGLETHREADED)? };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { RoUninitialize() };
        }
    }
    let _apartment = Apartment;
    register_windows_shortcut()?;
    let content = XmlDocument::new()?;
    content.LoadXml(&HSTRING::from(format!(
        "<toast><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
        escape_xml(title), escape_xml(body)
    )))?;
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))?;
    let setting = notifier.Setting()?;
    anyhow::ensure!(setting == NotificationSetting::Enabled,
        "notificações do launcher desativadas nas configurações do Windows (código {})", setting.0);
    notifier.Show(&ToastNotification::CreateToastNotification(&content)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invitation(id: &str) -> Invite {
        Invite {
            id: id.into(),
            sender: "Amigo".into(),
            room: "Santa Luz".into(),
            expires: 0,
        }
    }
    #[test]
    #[cfg(feature = "desktop")]
    fn escape_keeps_invite_text_in_the_toast() {
        assert_eq!(escape_xml("A & <B>"), "A &amp; &lt;B&gt;");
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
