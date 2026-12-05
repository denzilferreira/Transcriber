//! GNOME top-bar integration via the KStatusNotifierItem spec (the protocol
//! behind the AppIndicator extension on Fedora/Ubuntu GNOME).
//!
//! Exposes an indicator with a Start/Stop meeting menu, a recording icon and
//! a live elapsed-time label in the shell top bar. Runs a dedicated D-Bus
//! thread; commands reach the GTK main loop through a glib channel.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};

use zbus::zvariant::{Array, Dict, OwnedValue, ObjectPath, Signature, Structure, Value};

/// Commands the indicator sends to the UI thread.
pub enum IndicatorCmd {
    Start,
    Stop,
}

/// Updates the UI sends to the indicator thread.
enum IndicatorUpdate {
    State { recording: bool, elapsed: i64 },
}

/// Live state shared between the UI thread and the D-Bus interfaces.
#[derive(Default)]
struct Shared {
    recording: AtomicBool,
    elapsed: Mutex<i64>,
    label: Mutex<String>,
}

pub struct IndicatorHandle {
    tx: Sender<IndicatorUpdate>,
    _thread: std::thread::JoinHandle<()>,
}

impl IndicatorHandle {
    /// Push the current recording state / elapsed seconds to the top bar.
    pub fn set_state(&self, recording: bool, elapsed: i64) {
        // Unbounded channel: never blocks the UI.
        let _ = self.tx.send(IndicatorUpdate::State { recording, elapsed });
    }
}

/// Spawn the indicator. Returns `None` when no session bus or no
/// StatusNotifierWatcher (AppIndicator extension) is available.
pub fn spawn(cmd_tx: Sender<IndicatorCmd>) -> Option<IndicatorHandle> {
    let shared = Arc::new(Shared::default());
    let (tx, rx) = mpsc::channel::<IndicatorUpdate>();
    let thread = std::thread::Builder::new()
        .name("indicator".into())
        .spawn(move || run(shared, cmd_tx, rx))
        .ok()?;
    Some(IndicatorHandle { tx, _thread: thread })
}

fn run(shared: Arc<Shared>, cmd_tx: Sender<IndicatorCmd>, rx: mpsc::Receiver<IndicatorUpdate>) {
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("[indicator] no runtime: {e}");
            return;
        }
    };
    if let Err(e) = rt.block_on(serve(shared, cmd_tx, rx)) {
        eprintln!("[indicator] {e}");
    }
}

async fn serve(
    shared: Arc<Shared>,
    cmd_tx: Sender<IndicatorCmd>,
    rx: mpsc::Receiver<IndicatorUpdate>,
) -> zbus::Result<()> {
    let pid = std::process::id();
    let service = format!("org.kde.StatusNotifierItem-{pid}-1");
    let conn = zbus::connection::Builder::session()?
        .name(service.as_str())?
        .serve_at("/StatusNotifierItem", Sni(Arc::clone(&shared)))?
        .serve_at("/MenuBar", MenuBar { shared: Arc::clone(&shared), cmd_tx })?
        .build()
        .await?;

    // Register with the watcher (the shell extension). If it is missing the
    // item simply never shows up; nothing else breaks.
    match zbus::Proxy::new(&conn, "org.kde.StatusNotifierWatcher", "/StatusNotifierWatcher", "org.kde.StatusNotifierWatcher").await {
        Ok(proxy) => {
            if let Err(e) = proxy.call_method("RegisterStatusNotifierItem", &(service.clone())).await {
                eprintln!("[indicator] register failed: {e}");
            }
        }
        Err(_) => eprintln!("[indicator] no StatusNotifierWatcher; top-bar icon unavailable"),
    }

    // Pump UI updates and forward them as change signals.
    let mut prev_recording: Option<bool> = None;
    loop {
        let Ok(update) = rx.recv() else { return Ok(()) };
        let IndicatorUpdate::State { recording, elapsed } = update;
        shared.recording.store(recording, Ordering::Relaxed);
        *shared.elapsed.lock().unwrap() = elapsed;
        let new_label = label_text(recording, elapsed);
        let label_changed = {
            let mut label = shared.label.lock().unwrap();
            if *label != new_label {
                *label = new_label.clone();
                true
            } else {
                false
            }
        };
        if prev_recording != Some(recording) {
            emit(&conn, "/StatusNotifierItem", "org.kde.StatusNotifierItem", "NewIcon").await?;
            emit(&conn, "/StatusNotifierItem", "org.kde.StatusNotifierItem", "NewTitle").await?;
            emit(&conn, "/StatusNotifierItem", "org.kde.StatusNotifierItem", "NewAttentionIcon").await?;
            emit(&conn, "/MenuBar", "com.canonical.dbusmenu", "LayoutUpdated").await?;
            prev_recording = Some(recording);
        }
        emit(&conn, "/StatusNotifierItem", "org.kde.StatusNotifierItem", "NewToolTip").await?;
        if label_changed {
            properties_changed(&conn, &new_label).await?;
        }
    }
}

async fn emit(conn: &zbus::Connection, path: &str, iface: &str, member: &str) -> zbus::Result<()> {
    let msg = zbus::Message::signal(ObjectPath::try_from(path)?, iface, member)?.build(&())?;
    conn.send(&msg).await.map(|_| ())
}

/// The GNOME AppIndicator extension only refreshes its text when it sees a
/// PropertiesChanged for XAyatanaLabel (the Ubuntu label convention).
async fn properties_changed(conn: &zbus::Connection, label: &str) -> zbus::Result<()> {
    let mut changed = HashMap::new();
    changed.insert("XAyatanaLabel", owned(Value::from(label.to_owned())));
    let msg = zbus::Message::signal(
        ObjectPath::try_from("/StatusNotifierItem")?,
        "org.freedesktop.DBus.Properties",
        "PropertiesChanged",
    )?
    .build(&("org.kde.StatusNotifierItem", changed, Vec::<String>::new()))?;
    conn.send(&msg).await.map(|_| ())
}

fn fmt_elapsed(secs: i64) -> String {
    let s = secs.max(0);
    format!("{:02}:{:02}", s / 60, s % 60)
}

fn label_text(recording: bool, elapsed: i64) -> String {
    if recording {
        fmt_elapsed(elapsed)
    } else {
        String::new()
    }
}

// ---------------------------------------------------------------- SNI item

struct Sni(Arc<Shared>);

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Sni {
    #[zbus(property)]
    fn id(&self) -> String {
        "transcriber".into()
    }

    #[zbus(property)]
    fn category(&self) -> String {
        "AudioVideo".into()
    }

    #[zbus(property)]
    fn title(&self) -> String {
        if self.0.recording.load(Ordering::Relaxed) {
            "Transcriber — recording".into()
        } else {
            "Transcriber".into()
        }
    }

    #[zbus(property)]
    fn status(&self) -> String {
        "Active".into()
    }

    #[zbus(property)]
    fn icon_name(&self) -> String {
        if self.0.recording.load(Ordering::Relaxed) {
            "media-record-symbolic".into()
        } else {
            "audio-input-microphone-symbolic".into()
        }
    }

    #[zbus(property)]
    fn attention_icon_name(&self) -> String {
        self.icon_name()
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'static> {
        ObjectPath::try_from("/MenuBar").unwrap()
    }

    /// (icon name, regions, title, description)
    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<(i32, i32)>, String, String) {
        if self.0.recording.load(Ordering::Relaxed) {
            let elapsed = *self.0.elapsed.lock().unwrap();
            (
                String::new(),
                Vec::new(),
                "Transcriber — recording".into(),
                format!("{} elapsed — click to stop", fmt_elapsed(elapsed)),
            )
        } else {
            (
                String::new(),
                Vec::new(),
                "Transcriber".into(),
                "Click to start a meeting".into(),
            )
        }
    }

    // Ubuntu/GNOME AppIndicator extension convention: text label in the bar.
    #[zbus(property)]
    fn x_ayatana_label(&self) -> String {
        self.0.label.lock().unwrap().clone()
    }

    #[zbus(property)]
    fn x_ayatana_label_color(&self) -> u32 {
        if self.0.recording.load(Ordering::Relaxed) {
            0xD32F2F // red while recording
        } else {
            0x000000
        }
    }

    fn activate(&self, _x: i32, _y: i32) {}
    fn secondary_activate(&self, _x: i32, _y: i32) {}
    fn context_menu(&self, _x: i32, _y: i32) {}
    fn scroll(&self, _delta: i32, _orientation: String) {}
}

// ------------------------------------------------------------------- menu

struct MenuBar {
    shared: Arc<Shared>,
    cmd_tx: Sender<IndicatorCmd>,
}

const ID_START: i32 = 1;
const ID_STOP: i32 = 2;

fn owned(v: Value<'static>) -> OwnedValue {
    v.try_to_owned().expect("plain data, no fds")
}

fn item_props(id: i32, recording: bool) -> HashMap<String, OwnedValue> {
    let visible = matches!(
        (id, recording),
        (ID_START, false) | (ID_STOP, true)
    );
    let label = if id == ID_START { "Start meeting" } else { "Stop meeting" };
    let mut m = HashMap::new();
    m.insert("label".into(), owned(Value::from(label)));
    m.insert("enabled".into(), owned(Value::from(true)));
    m.insert("visible".into(), owned(Value::from(visible)));
    m.insert("type".into(), owned(Value::from("standard")));
    m
}

fn layout_to_value(id: i32, props: HashMap<String, OwnedValue>, children: Vec<OwnedValue>) -> OwnedValue {
    let s_sig = Signature::try_from("s").unwrap();
    let v_sig = Signature::try_from("v").unwrap();
    let mut dict = Dict::new(&s_sig, &v_sig);
    for (k, v) in props {
        dict.add(k, v).expect("a{sv}");
    }
    let mut arr = Array::new(&v_sig);
    for child in children {
        arr.append(Value::from(child)).expect("av");
    }
    let structure = Structure::from((id, Value::Dict(dict), Value::Array(arr)));
    Value::from(structure)
        .try_to_owned()
        .expect("plain data, no fds")
}

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl MenuBar {
    #[zbus(property)]
    fn version(&self) -> u32 {
        1
    }

    #[zbus(property)]
    fn status(&self) -> String {
        "normal".into()
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> String {
        String::new()
    }

    #[zbus(property)]
    fn text_direction(&self) -> String {
        "ltr".into()
    }

    fn get_layout(
        &self,
        _parent_id: i32,
        _recursion_depth: i32,
        _property_names: Vec<String>,
    ) -> (u32, (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>)) {
        let recording = self.shared.recording.load(Ordering::Relaxed);
        let root_props: HashMap<String, OwnedValue> = HashMap::new();
        let children: Vec<OwnedValue> = vec![
            layout_to_value(ID_START, item_props(ID_START, recording), Vec::new()),
            layout_to_value(ID_STOP, item_props(ID_STOP, recording), Vec::new()),
        ];
        (0, (0, root_props, children))
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        _property_names: Vec<String>,
    ) -> Vec<(i32, HashMap<String, OwnedValue>)> {
        let recording = self.shared.recording.load(Ordering::Relaxed);
        ids.iter()
            .map(|id| (*id, item_props(*id, recording)))
            .collect()
    }

    fn get_property(&self, id: i32, name: String) -> OwnedValue {
        let recording = self.shared.recording.load(Ordering::Relaxed);
        let props = item_props(id, recording);
        props.get(&name).cloned().unwrap_or_else(|| owned(Value::from("")))
    }

    fn event(&self, id: i32, event_id: String, _data: OwnedValue, _timestamp: u32) {
        if event_id == "clicked" {
            let cmd = match id {
                ID_START => Some(IndicatorCmd::Start),
                ID_STOP => Some(IndicatorCmd::Stop),
                _ => None,
            };
            if let Some(cmd) = cmd {
                let _ = self.cmd_tx.send(cmd);
            }
        }
    }

    fn event_group(&self, messages: Vec<(i32, String, OwnedValue)>) -> Vec<u32> {
        for (id, event, data) in messages {
            self.event(id, event, data, 0);
        }
        Vec::new()
    }

    fn about_show(&self, _id: i32) -> bool {
        false
    }
}
