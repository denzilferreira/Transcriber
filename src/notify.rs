//! Desktop notifications via org.freedesktop.Notifications (D-Bus).
//!
//! Works on the host and inside Flatpak (the session bus exposes a
//! notification portal proxy; manifest needs
//! `--talk-name=org.freedesktop.Notifications`).

use gtk::gio::{self, prelude::*};
use gtk::glib;

pub struct Notifier {
    conn: gio::DBusConnection,
}

impl Notifier {
    pub fn new() -> Option<Self> {
        gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>)
            .ok()
            .map(|conn| Notifier { conn })
    }

    /// Send (or update, when `replaces` is a live id) a notification.
    /// Returns the notification id, or None if the service is unreachable.
    pub fn notify(&self, replaces: u32, summary: &str, body: &str) -> Option<u32> {
        let actions = glib::Variant::array_from_iter::<String>(std::iter::empty());
        let hints = glib::VariantDict::new(None).end(); // empty a{sv}
        let params = glib::Variant::tuple_from_iter([
            "Transcriber".to_variant(),
            replaces.to_variant(),
            "audio-input-microphone-symbolic".to_variant(),
            summary.to_variant(),
            body.to_variant(),
            actions,
            hints,
            0i32.to_variant(), // default expiry
        ]);
        let reply_ty = glib::VariantType::new("(u)").ok()?;
        let reply = self
            .conn
            .call_sync(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                "org.freedesktop.Notifications",
                "Notify",
                Some(&params),
                Some(reply_ty.as_ref()),
                gio::DBusCallFlags::NONE,
                2000,
                None::<&gio::Cancellable>,
            )
            .ok()?;
        reply.get::<(u32,)>().map(|(id,)| id)
    }

    pub fn close(&self, id: u32) {
        if id == 0 {
            return;
        }
        let params = glib::Variant::tuple_from_iter([id.to_variant()]);
        let _ = self.conn.call_sync(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
            "CloseNotification",
            Some(&params),
            None,
            gio::DBusCallFlags::NONE,
            2000,
            None::<&gio::Cancellable>,
        );
    }
}
