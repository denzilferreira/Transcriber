//! GTK 4 / libadwaita UI: a notes-first layout.
//!
//! Sidebar with meeting history + a prominent record button; the main pane is
//! a document: live draft notes while recording, then the final notes.

use crate::config::{self, Config};
use crate::indicator;
use crate::llm::{self, Client};
use crate::md::md_to_pango;
use crate::notify::Notifier;
use crate::pipewire::{self, Chunk, Recorder};
use crate::session::{self, extract_title, fmt_ts, Meeting, Segment};
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};

const CSS: &str = "
.rec-dot {
  background-color: @error_color;
  border-radius: 99px;
  min-width: 12px;
  min-height: 12px;
}
.doc-title { font-size: 1.7em; font-weight: 800; }
.doc-meta { opacity: 0.65; }
.section-head { font-weight: 700; margin-top: 18px; }
";

#[derive(Debug)]
enum UiEvent {
    Segment(Segment),
    DraftUpdated {
        text: String,
        consumed: usize,
    },
    DraftFailed,
    Finished {
        meeting: Box<Meeting>,
        error: Option<String>,
    },
}

/// How often the summarizer rewrites the live draft while recording.
const DRAFT_INTERVAL_SECS: i64 = 20;

#[derive(Clone)]
struct Widgets {
    window: adw::ApplicationWindow,
    stack: gtk::Stack,
    toast_overlay: adw::ToastOverlay,
    meeting_list: gtk::ListBox,
    search: gtk::SearchEntry,
    record_btn: gtk::Button,
    stop_btn: gtk::Button,
    live_elapsed: gtk::Label,
    live_notes: gtk::Label,
    live_status: gtk::Label,
    live_scroller: gtk::ScrolledWindow,
    live_banner: adw::Banner,
    doc_scroller: gtk::ScrolledWindow,
    mic_level: gtk::LevelBar,
    sys_level: gtk::LevelBar,
}

#[derive(Clone)]
struct State {
    config: Rc<RefCell<Config>>,
    widgets: Widgets,
    meetings: Rc<RefCell<Vec<Meeting>>>,
    recording: Rc<Cell<bool>>,
    session: Rc<RefCell<Meeting>>,
    recorders: Rc<RefCell<Vec<Recorder>>>,
    levels: Rc<RefCell<Vec<Arc<AtomicU32>>>>,
    workers: Rc<RefCell<Vec<std::thread::JoinHandle<()>>>>,
    chunk_tx: Rc<RefCell<Option<Sender<Chunk>>>>,
    rec_start: Rc<Cell<i64>>,
    doc_meeting: Rc<RefCell<Option<Meeting>>>,
    ui_tx: mpsc::Sender<UiEvent>,
    done: Rc<Cell<bool>>,
    notifier: Option<Rc<Notifier>>,
    notify_id: Rc<Cell<u32>>,
    notify_min: Rc<Cell<u64>>,
    draft: Rc<RefCell<String>>,
    draft_busy: Rc<Cell<bool>>,
    drafted_len: Rc<Cell<usize>>,
    last_draft: Rc<Cell<i64>>,
    segs: Arc<Mutex<Vec<Segment>>>,
    indicator: Option<Rc<indicator::IndicatorHandle>>,
}

impl State {
    fn notify(&self, replaces: bool, summary: &str, body: &str) {
        if let Some(n) = &self.notifier {
            let replaces = if replaces { self.notify_id.get() } else { 0 };
            if let Some(id) = n.notify(replaces, summary, body) {
                self.notify_id.set(id);
            }
        }
    }

    fn close_notify(&self) {
        if let Some(n) = &self.notifier {
            n.close(self.notify_id.get());
        }
        self.notify_id.set(0);
        self.notify_min.set(0);
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// Safe usage of glib qdata for plain f64 values we set ourselves.
fn set_row_f64(row: &gtk::ListBoxRow, key: &str, value: f64) {
    unsafe { row.set_data(key, value) };
}

fn row_f64(row: &gtk::ListBoxRow, key: &str) -> Option<f64> {
    unsafe { row.data::<f64>(key) }.map(|p| unsafe { *p.as_ref() })
}

fn toast(state: &State, msg: &str) {
    let t = adw::Toast::builder().title(msg).timeout(4).build();
    state.widgets.toast_overlay.add_toast(t);
}

fn css_label(text: &str, classes: &[&str]) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    for c in classes {
        label.add_css_class(c);
    }
    label
}

// --------------------------------------------------------------------- public

pub fn build_ui(app: &adw::Application, smoke: bool, autotest: bool) {
    let config = Rc::new(RefCell::new(Config::load()));

    let provider = gtk::CssProvider::new();
    let _ = provider.load_from_data(CSS);
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Transcriber")
        .default_width(1180)
        .default_height(760)
        .build();

    // ---- sidebar widgets
    let search = gtk::SearchEntry::builder()
        .placeholder_text("Search meetings")
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .hexpand(true)
        .build();
    let meeting_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Single)
        .build();
    meeting_list.add_css_class("navigation-sidebar");

    let record_btn = gtk::Button::builder()
        .css_classes(["suggested-action", "pill"])
        .hexpand(true)
        .build();
    let record_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    record_box.append(&gtk::Image::from_icon_name("audio-input-microphone-symbolic"));
    record_box.append(&gtk::Label::new(Some("Record meeting")));
    record_btn.set_child(Some(&record_box));

    // ---- content widgets
    let stack = gtk::Stack::builder()
        .transition_type(gtk::StackTransitionType::Crossfade)
        .build();

    // live recording page
    let live_toolbar = adw::ToolbarView::new();
    let live_header = gtk::HeaderBar::new();
    let live_title_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    dot.add_css_class("rec-dot");
    live_title_box.append(&dot);
    let live_elapsed = gtk::Label::new(Some("00:00"));
    live_title_box.append(&live_elapsed);
    live_header.set_title_widget(Some(&live_title_box));

    let levels_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    levels_box.set_tooltip_text(Some("Mic / System audio levels"));
    let mic_level = gtk::LevelBar::builder().min_value(0.0).max_value(1.0).build();
    mic_level.set_size_request(48, -1);
    let sys_level = gtk::LevelBar::builder().min_value(0.0).max_value(1.0).build();
    sys_level.set_size_request(48, -1);
    levels_box.append(&css_label("mic", &["caption", "dim-label"]));
    levels_box.append(&mic_level);
    levels_box.append(&css_label("sys", &["caption", "dim-label"]));
    levels_box.append(&sys_level);
    live_header.pack_start(&levels_box);

    let stop_btn = gtk::Button::builder()
        .label("Stop")
        .css_classes(["destructive-action", "pill"])
        .build();
    live_header.pack_end(&stop_btn);
    live_toolbar.add_top_bar(&live_header);

    let live_banner = adw::Banner::builder().build();
    live_banner.set_revealed(false);
    live_toolbar.add_top_bar(&live_banner);

    let live_scroller = gtk::ScrolledWindow::builder().vexpand(true).build();
    let live_clamp = adw::Clamp::builder()
        .maximum_size(760)
        .tightening_threshold(640)
        .margin_top(18)
        .margin_bottom(36)
        .build();
    let live_doc = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let live_doc_title = gtk::Label::new(Some("Draft notes"));
    live_doc_title.set_xalign(0.0);
    live_doc_title.add_css_class("doc-title");
    live_doc.append(&live_doc_title);
    let live_status = css_label(
        "Listening — the first draft appears shortly…",
        &["caption", "dim-label"],
    );
    live_status.set_xalign(0.0);
    live_doc.append(&live_status);
    let live_notes = gtk::Label::builder()
        .xalign(0.0)
        .use_markup(true)
        .wrap(true)
        .selectable(true)
        .build();
    live_doc.append(&live_notes);
    live_clamp.set_child(Some(&live_doc));
    live_scroller.set_child(Some(&live_clamp));
    live_toolbar.set_content(Some(&live_scroller));

    // saved-meeting document page
    let doc_toolbar = adw::ToolbarView::new();
    let doc_header = gtk::HeaderBar::new();
    let doc_delete_btn = gtk::Button::builder()
        .icon_name("user-trash-symbolic")
        .tooltip_text("Delete meeting")
        .css_classes(["destructive-action"])
        .build();
    let doc_open_btn = gtk::Button::builder()
        .icon_name("folder-open-symbolic")
        .tooltip_text("Open folder")
        .build();
    let doc_copy_btn = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .tooltip_text("Copy transcript")
        .build();
    doc_header.pack_end(&doc_delete_btn);
    doc_header.pack_end(&doc_open_btn);
    doc_header.pack_end(&doc_copy_btn);
    doc_toolbar.add_top_bar(&doc_header);
    let doc_scroller = gtk::ScrolledWindow::builder().vexpand(true).build();
    doc_toolbar.set_content(Some(&doc_scroller));

    // empty state page
    let big_btn = gtk::Button::builder()
        .label("Start recording")
        .css_classes(["suggested-action", "pill"])
        .halign(gtk::Align::Center)
        .build();
    let status_page = adw::StatusPage::builder()
        .icon_name("audio-input-microphone-symbolic")
        .title("No meeting selected")
        .description(
            "Record a meeting and Transcriber will capture both your\n\
             microphone and your computer's audio, then write up notes.",
        )
        .child(&big_btn)
        .build();

    stack.add_named(&status_page, Some("empty"));
    stack.add_named(&live_toolbar, Some("live"));
    stack.add_named(&doc_toolbar, Some("doc"));
    stack.set_visible_child_name("empty");

    // ---- assemble split view
    let sidebar = build_sidebar(&search, &meeting_list, &record_btn);
    let split = adw::OverlaySplitView::builder()
        .sidebar(&sidebar)
        .content(&stack)
        .build();
    let toast_overlay = adw::ToastOverlay::new();
    toast_overlay.set_child(Some(&split));
    window.set_content(Some(&toast_overlay));

    // ---- shared state
    let (ui_tx, ui_rx) = mpsc::channel::<UiEvent>();
    let mut state = State {
        config,
        widgets: Widgets {
            window: window.clone(),
            stack,
            toast_overlay,
            meeting_list,
            search,
            record_btn,
            stop_btn,
            live_elapsed,
            live_notes,
            live_status,
            live_scroller,
            live_banner,
            doc_scroller,
            mic_level,
            sys_level,
        },
        meetings: Rc::new(RefCell::new(Vec::new())),
        recording: Rc::new(Cell::new(false)),
        session: Rc::new(RefCell::new(Meeting::default())),
        recorders: Rc::new(RefCell::new(Vec::new())),
        levels: Rc::new(RefCell::new(Vec::new())),
        workers: Rc::new(RefCell::new(Vec::new())),
        chunk_tx: Rc::new(RefCell::new(None)),
        rec_start: Rc::new(Cell::new(0)),
        doc_meeting: Rc::new(RefCell::new(None)),
        ui_tx,
        done: Rc::new(Cell::new(false)),
        notifier: Notifier::new().map(Rc::new),
        notify_id: Rc::new(Cell::new(0)),
        notify_min: Rc::new(Cell::new(0)),
        draft: Rc::new(RefCell::new(String::new())),
        draft_busy: Rc::new(Cell::new(false)),
        drafted_len: Rc::new(Cell::new(0)),
        last_draft: Rc::new(Cell::new(0)),
        segs: Arc::new(Mutex::new(Vec::new())),
        indicator: None,
    };

    // ---- GNOME top-bar indicator (KStatusNotifierItem)
    if !smoke && !autotest {
        let (ind_tx, ind_rx) = mpsc::channel::<indicator::IndicatorCmd>();
        state.indicator = indicator::spawn(ind_tx).map(Rc::new);
        let ind_rx = Rc::new(RefCell::new(ind_rx));
        glib::timeout_add_local(
            std::time::Duration::from_millis(250),
            glib::clone!(#[strong] state, move || {
                while let Ok(cmd) = ind_rx.borrow().try_recv() {
                    let recording = state.recording.get();
                    match cmd {
                        indicator::IndicatorCmd::Start if !recording => start_recording(&state),
                        indicator::IndicatorCmd::Stop if recording => stop_recording(&state),
                        _ => {}
                    }
                }
                glib::ControlFlow::Continue
            }),
        );
    }

    // ---- event pump: drain worker-thread events into the main context
    let ui_rx = Rc::new(RefCell::new(ui_rx));
    glib::timeout_add_local(
        std::time::Duration::from_millis(100),
        glib::clone!(#[strong] state, move || {
            while let Ok(ev) = ui_rx.borrow().try_recv() {
                match ev {
                    UiEvent::Segment(seg) => add_segment(&state, seg),
                    UiEvent::DraftUpdated { text, consumed } => {
                        state.draft_busy.set(false);
                        state.draft.replace(text.clone());
                        state.drafted_len.set(consumed);
                        let _ = state
                            .widgets
                            .live_notes
                            .set_markup(&crate::md::md_to_pango(&text));
                        let elapsed = now_secs() - state.rec_start.get();
                        state.widgets.live_status.set_text(&format!(
                            "Draft updated at {}",
                            fmt_ts(elapsed as f64)
                        ));
                        let adj = state.widgets.live_scroller.vadjustment();
                        adj.set_value(adj.upper() - adj.page_size());
                        if std::env::var("TRANSCRIBER_AUTOSTOP_MS").is_ok() {
                            println!("[autotest] draft updated: {} chars", text.len());
                        }
                    }
                    UiEvent::DraftFailed => state.draft_busy.set(false),
                    UiEvent::Finished { meeting, error } => {
                        recording_finished(&state, *meeting, error)
                    }
                }
            }
            glib::ControlFlow::Continue
        }),
    );

    // ---- signals
    state.widgets.record_btn.connect_clicked({
        let state = state.clone();
        move |_| start_recording(&state)
    });
    big_btn.connect_clicked({
        let state = state.clone();
        move |_| start_recording(&state)
    });
    state.widgets.stop_btn.connect_clicked({
        let state = state.clone();
        move |_| stop_recording(&state)
    });
    state.widgets.search.connect_search_changed({
        let list = state.widgets.meeting_list.clone();
        move |_| list.invalidate_filter()
    });
    state.widgets.meeting_list.connect_row_activated(glib::clone!(#[strong] state, move |_list, row| {
        if state.recording.get() {
            toast(&state, "Stop the current recording first.");
            return;
        }
        if let Some(ts) = row_f64(row, "ts") {
            let meeting = state
                .meetings
                .borrow()
                .iter()
                .find(|m| (m.start_ts - ts).abs() < 0.5)
                .cloned();
            if let Some(m) = meeting {
                show_document(&state, m);
            }
        }
    }));
    state.widgets.meeting_list.set_filter_func(glib::clone!(#[strong] state, move |row| {
        let q = state.widgets.search.text().to_lowercase();
        let q = q.trim().to_string();
        if q.is_empty() {
            return true;
        }
        let Some(ts) = row_f64(row, "ts") else {
            return false;
        };
        let meetings = state.meetings.borrow();
        match meetings.iter().find(|m| (m.start_ts - ts).abs() < 0.5) {
            Some(m) => {
                let notes: String = m.notes.chars().take(2000).collect();
                format!("{} {}", m.display_title(), notes)
                    .to_lowercase()
                    .contains(&q)
            }
            None => false,
        }
    }));

    doc_copy_btn.connect_clicked(glib::clone!(#[strong] state, move |_| {
        let Some(m) = state.doc_meeting.borrow().clone() else { return };
        let text = if !m.segments.is_empty() {
            m.transcript_text()
        } else {
            m.notes.clone()
        };
        state.widgets.window.clipboard().set_text(&text);
        toast(&state, "Copied to clipboard.");
    }));
    doc_open_btn.connect_clicked(glib::clone!(#[strong] state, move |_| {
        let Some(Some(folder)) = state.doc_meeting.borrow().as_ref().map(|m| m.folder.clone())
        else {
            return;
        };
        let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(&folder)));
        launcher.launch(Some(&state.widgets.window), gio::Cancellable::NONE, |_res| {});
    }));
    doc_delete_btn.connect_clicked(glib::clone!(#[strong] state, move |_| {
        let Some(m) = state.doc_meeting.borrow().clone() else { return };
        let dialog = adw::MessageDialog::builder()
            .transient_for(&state.widgets.window)
            .modal(true)
            .heading("Delete this meeting?")
            .body("The notes and transcript will be permanently removed.")
            .build();
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("delete", "Delete");
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        dialog.connect_response(
            None,
            glib::clone!(#[strong] state, move |_, resp| {
                if resp == "delete" {
                    session::delete_meeting(&m);
                    state.doc_meeting.replace(None);
                    state.widgets.stack.set_visible_child_name("empty");
                    refresh_meetings(&state);
                }
            }),
        );
        dialog.present();
    }));

    // ---- window actions
    let prefs_action = gio::SimpleAction::new("preferences", None);
    prefs_action.connect_activate(glib::clone!(#[strong] state, move |_, _| open_preferences(&state)));
    window.add_action(&prefs_action);
    let about_action = gio::SimpleAction::new("about", None);
    about_action.connect_activate(glib::clone!(#[strong] state, move |_, _| open_about(&state)));
    window.add_action(&about_action);

    // ---- close request guard
    window.connect_close_request(glib::clone!(#[strong] state, move |_| {
        if !state.recording.get() {
            return glib::Propagation::Proceed;
        }
        let dialog = adw::MessageDialog::builder()
            .transient_for(&state.widgets.window)
            .modal(true)
            .heading("A meeting is being recorded")
            .body("Closing now will discard the recording and its draft notes.")
            .build();
        dialog.add_response("cancel", "Keep recording");
        dialog.add_response("quit", "Stop and quit");
        dialog.set_response_appearance("quit", adw::ResponseAppearance::Destructive);
        dialog.connect_response(
            None,
            glib::clone!(#[strong] state, move |_, resp| {
                if resp == "quit" {
                    for r in state.recorders.borrow_mut().iter_mut() {
                        r.stop();
                    }
                    state.widgets.window.close();
                }
            }),
        );
        dialog.present();
        glib::Propagation::Stop
    }));

    // ---- 1 s tick: elapsed time, level bars, dead-recorder watchdog
    glib::timeout_add_seconds_local(
        1,
        glib::clone!(#[strong] state, move || {
            if state.recording.get() {
                let elapsed = now_secs() - state.rec_start.get();
                state.widgets.live_elapsed.set_text(&fmt_ts(elapsed as f64));
                if let Some(ind) = &state.indicator {
                    ind.set_state(true, elapsed);
                }
                let mins = elapsed.max(0) as u64 / 60;
                if mins > state.notify_min.get() {
                    state.notify_min.set(mins);
                    state.notify(
                        true,
                        "Recording meeting",
                        &format!("{} elapsed", fmt_ts(elapsed as f64)),
                    );
                }
                let levels = state.levels.borrow();
                let mic = levels.first().map(|l| f32::from_bits(l.load(Ordering::Relaxed)));
                let sys = levels.get(1).map(|l| f32::from_bits(l.load(Ordering::Relaxed)));
                state.widgets.mic_level.set_value(mic.unwrap_or(0.0) as f64);
                state.widgets.sys_level.set_value(sys.unwrap_or(0.0) as f64);
                let all_dead = {
                    let recs = state.recorders.borrow();
                    !recs.is_empty() && recs.iter().all(|r| r.is_dead())
                };
                if all_dead {
                    toast(&state, "Audio capture stopped unexpectedly — check the selected devices.");
                    stop_recording(&state);
                    return glib::ControlFlow::Continue;
                }
                maybe_update_draft(&state);
            }
            glib::ControlFlow::Continue
        }),
    );

    refresh_meetings(&state);
    window.present();

    // Screenshot/demo aid: open Preferences right away.
    if std::env::var("TRANSCRIBER_AUTOPREFS").is_ok() {
        println!("[autotest] autoprefs hook armed");
        let s = state.clone();
        glib::timeout_add_local(std::time::Duration::from_millis(600), move || {
            println!("[autotest] opening preferences");
            open_preferences(&s);
            glib::ControlFlow::Break
        });
    }

    if smoke {
        println!("[smoke] window realized: {}", window.is_realized());
        let app = app.clone();
        glib::timeout_add_local(std::time::Duration::from_millis(1500), move || {
            app.quit();
            glib::ControlFlow::Break
        });
    }
    if autotest {
        let s = state.clone();
        glib::timeout_add_local(std::time::Duration::from_millis(1500), move || {
            println!("[autotest] starting recording");
            start_recording(&s);
            glib::ControlFlow::Break
        });
        let s = state.clone();
        let stop_ms: u64 = std::env::var("TRANSCRIBER_AUTOSTOP_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(7000);
        glib::timeout_add_local(std::time::Duration::from_millis(stop_ms), move || {
            println!("[autotest] stopping recording");
            stop_recording(&s);
            glib::ControlFlow::Break
        });
        let s = state.clone();
        let app = app.clone();
        let start = std::time::Instant::now();
        let stay_ms: u64 = std::env::var("TRANSCRIBER_AUTOSTAY_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        glib::timeout_add_local(std::time::Duration::from_millis(500), move || {
            if s.done.get() && start.elapsed().as_millis() as u64 > stop_ms + stay_ms + 1500 {
                println!("[autotest] finished, quitting");
                app.quit();
                glib::ControlFlow::Break
            } else if start.elapsed().as_secs() > 180 {
                println!("[autotest] timeout, quitting");
                app.quit();
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }
}

// --------------------------------------------------------------------- helpers

fn build_sidebar(
    search: &gtk::SearchEntry,
    meeting_list: &gtk::ListBox,
    record_btn: &gtk::Button,
) -> gtk::Box {
    let toolbar = adw::ToolbarView::new();
    let header = gtk::HeaderBar::new();
    let title = gtk::Label::new(Some("Transcriber"));
    title.add_css_class("title");
    header.set_title_widget(Some(&title));
    let menu = gio::Menu::new();
    menu.append(Some("Preferences"), Some("win.preferences"));
    menu.append(Some("About Transcriber"), Some("win.about"));
    let menu_btn = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .menu_model(&menu)
        .build();
    header.pack_end(&menu_btn);
    toolbar.add_top_bar(&header);

    let inner = gtk::Box::new(gtk::Orientation::Vertical, 0);
    inner.append(search);
    inner.append(meeting_list);
    let scroller = gtk::ScrolledWindow::builder().vexpand(true).build();
    scroller.set_child(Some(&inner));
    toolbar.set_content(Some(&scroller));

    let bottom = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    bottom.set_margin_top(6);
    bottom.set_margin_bottom(12);
    bottom.set_margin_start(12);
    bottom.set_margin_end(12);
    bottom.append(record_btn);
    toolbar.add_bottom_bar(&bottom);

    let wrapper = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    wrapper.add_css_class("sidebar");
    wrapper.set_size_request(280, -1);
    wrapper.append(&toolbar);
    wrapper
}

fn refresh_meetings(state: &State) {
    let meetings = session::load_meetings(&state.config.borrow());
    *state.meetings.borrow_mut() = meetings.clone();

    let list = &state.widgets.meeting_list;
    while let Some(row) = list.row_at_index(0) {
        list.remove(&row);
    }
    for m in &meetings {
        let row = gtk::ListBoxRow::new();
        set_row_f64(&row, "ts", m.start_ts);
        let box_ = gtk::Box::new(gtk::Orientation::Vertical, 2);
        box_.set_margin_top(6);
        box_.set_margin_bottom(6);
        box_.set_margin_start(6);
        box_.set_margin_end(6);
        let title = gtk::Label::new(Some(&m.display_title()));
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title.add_css_class("heading");
        let subtitle = gtk::Label::new(Some(&m.subtitle()));
        subtitle.set_xalign(0.0);
        subtitle.add_css_class("dim-label");
        subtitle.add_css_class("caption");
        box_.append(&title);
        box_.append(&subtitle);
        row.set_child(Some(&box_));
        list.append(&row);
    }
}

fn show_document(state: &State, meeting: Meeting) {
    let clamp = adw::Clamp::builder()
        .maximum_size(760)
        .tightening_threshold(640)
        .margin_top(24)
        .margin_bottom(48)
        .build();
    let box_ = gtk::Box::new(gtk::Orientation::Vertical, 10);

    let title = gtk::Label::new(Some(&meeting.display_title()));
    title.set_xalign(0.0);
    title.set_wrap(true);
    title.add_css_class("doc-title");
    box_.append(&title);

    let mut meta_bits = vec![meeting.subtitle()];
    if !meeting.stt_model.is_empty() {
        meta_bits.push(meeting.stt_model.clone());
    }
    let meta = gtk::Label::new(Some(&meta_bits.join(" · ")));
    meta.set_xalign(0.0);
    meta.add_css_class("doc-meta");
    box_.append(&meta);

    if !meeting.notes.is_empty() {
        let notes = gtk::Label::builder()
            .xalign(0.0)
            .use_markup(true)
            .wrap(true)
            .selectable(true)
            .margin_top(10)
            .build();
        let _ = notes.set_markup(&md_to_pango(&meeting.notes));
        box_.append(&notes);
    } else if !meeting.segments.is_empty() {
        box_.append(&css_label(
            "No notes were generated for this meeting.",
            &["dim-label"],
        ));
    } else {
        box_.append(&css_label("This meeting has no content.", &["dim-label"]));
    }

    clamp.set_child(Some(&box_));
    state.widgets.doc_scroller.set_child(Some(&clamp));
    *state.doc_meeting.borrow_mut() = Some(meeting);
    state.widgets.stack.set_visible_child_name("doc");
}

fn add_segment(state: &State, _seg: Segment) {
    if !state.recording.get() {
        return;
    }
    let n = state.segs.lock().unwrap().len();
    if state.draft.borrow().is_empty() {
        state
            .widgets
            .live_status
            .set_text(&format!("Listening — {n} line{} transcribed…", if n == 1 { "" } else { "s" }));
    }
}

/// Kick off a draft-notes rewrite in the background if the meeting has new
/// transcript since the last draft and none is in flight.
fn maybe_update_draft(state: &State) {
    if state.draft_busy.get() || !state.recording.get() {
        return;
    }
    let now = now_secs();
    if now - state.last_draft.get() < DRAFT_INTERVAL_SECS {
        return;
    }
    let segments = state.segs.lock().unwrap().clone();
    let consumed = state.drafted_len.get();
    if segments.len() <= consumed {
        return;
    }
    let new_lines = session::transcript_of(&segments[consumed..]);
    let draft = state.draft.borrow().clone();
    let cfg = Arc::new(state.config.borrow().clone());
    let sender = state.ui_tx.clone();
    let produced = segments.len();
    state.draft_busy.set(true);
    state.last_draft.set(now);
    std::thread::spawn(move || {
        let client = Client::new(&cfg.chat_base(), &cfg.chat_key());
        let system = if cfg.system_prompt.is_empty() {
            llm::DRAFT_SYSTEM.to_string()
        } else {
            cfg.system_prompt.clone()
        };
        let prompt = if draft.is_empty() {
            format!(
                "A meeting is in progress. Write the meeting notes so far from \
                 this transcript:\n\n{new_lines}"
            )
        } else {
            format!(
                "Notes so far:\n\n{draft}\n\nNew transcript lines since then:\n\n\
                 {new_lines}\n\nUpdate the notes with the new information."
            )
        };
        match client.chat(&system, &prompt, &cfg.chat_model) {
            Ok(text) => {
                let _ = sender.send(UiEvent::DraftUpdated {
                    text,
                    consumed: produced,
                });
            }
            Err(e) => {
                eprintln!("[draft] update failed: {e}");
                let _ = sender.send(UiEvent::DraftFailed);
            }
        }
    });
}

fn scroll_live_reset(state: &State) {
    state.segs.lock().unwrap().clear();
    state.draft.replace(String::new());
    state.draft_busy.set(false);
    state.drafted_len.set(0);
    state.last_draft.set(0);
    state.widgets.live_notes.set_text("");
    state
        .widgets
        .live_status
        .set_text("Listening — the first draft appears shortly…");
}

// --------------------------------------------------------------------- recording

fn start_recording(state: &State) {
    if state.recording.get() {
        return;
    }
    let cfg = Arc::new(state.config.borrow().clone());

    let mic_id = pipewire::resolve_node_id(&cfg.mic_source, "mic");
    let sys_id = pipewire::resolve_node_id(&cfg.sys_source, "system");

    let (tx, rx) = mpsc::channel::<Chunk>();
    let mut recorders = Vec::new();
    let mut levels = Vec::new();
    for (label, node_id) in [("Me", mic_id), ("Them", sys_id)] {
        match Recorder::start(
            label,
            node_id,
            tx.clone(),
            cfg.chunk_seconds as f64,
            cfg.silence_threshold as i64,
        ) {
            Ok(r) => {
                levels.push(r.level.clone());
                recorders.push(r);
            }
            Err(e) => {
                for mut r in recorders {
                    r.stop();
                }
                eprintln!("[autotest] capture start failed: {e}");
                toast(state, &format!("Could not start capture: {e}"));
                return;
            }
        }
    }

    // transcription workers
    let rx = Arc::new(Mutex::new(rx));
    let client = Arc::new(Client::new(&cfg.stt_base(), &cfg.stt_key()));
    let mut workers = Vec::new();
    for _ in 0..3 {
        let rx = rx.clone();
        let client = client.clone();
        let sender = state.ui_tx.clone();
        let cfg = cfg.clone();
        let segs = state.segs.clone();
        workers.push(std::thread::spawn(move || loop {
            let chunk = match rx.lock().unwrap().recv() {
                Ok(c) => c,
                Err(_) => break,
            };
            let mut text = client
                .transcribe(&chunk.wav, &cfg.stt_model, &cfg.language)
                .unwrap_or_default();
            if text.is_empty() {
                text = client
                    .transcribe(&chunk.wav, &cfg.stt_model, &cfg.language)
                    .unwrap_or_else(|e| {
                        eprintln!("[transcriber] chunk at {:.1}s failed: {e}", chunk.start);
                        String::new()
                    });
            }
            if !text.is_empty() {
                let seg = Segment {
                    start: chunk.start,
                    duration: chunk.duration,
                    text,
                };
                // Store directly so chunks that finish after the user hit
                // Stop still make it into the transcript and summary.
                session::add_segment_to(&mut segs.lock().unwrap(), seg.clone());
                let _ = sender.send(UiEvent::Segment(seg));
            }
        }));
    }

    let now = now_secs();
    *state.session.borrow_mut() = Meeting {
        start_ts: now as f64,
        mic_name: if cfg.mic_source.is_empty() {
            "default".into()
        } else {
            cfg.mic_source.clone()
        },
        sys_name: if cfg.sys_source.is_empty() {
            "default".into()
        } else {
            cfg.sys_source.clone()
        },
        stt_model: cfg.stt_model.clone(),
        chat_model: cfg.chat_model.clone(),
        ..Default::default()
    };
    scroll_live_reset(state);
    state.widgets.live_banner.set_revealed(false);

    *state.recorders.borrow_mut() = recorders;
    *state.levels.borrow_mut() = levels;
    *state.workers.borrow_mut() = workers;
    *state.chunk_tx.borrow_mut() = Some(tx);
    state.rec_start.set(now);
    state.recording.set(true);
    if let Some(ind) = &state.indicator {
        ind.set_state(true, 0);
    }
    state.widgets.record_btn.set_sensitive(false);
    state.widgets.stack.set_visible_child_name("live");

    state.notify_min.set(0);
    state.notify(false, "Recording started", "Capturing microphone and system audio…");
}

fn stop_recording(state: &State) {
    if !state.recording.get() {
        return;
    }
    state.recording.set(false);
    if let Some(ind) = &state.indicator {
        ind.set_state(false, 0);
    }
    let duration = (now_secs() - state.rec_start.get()).max(0) as f64;

    // Stopping the recorders flushes their final chunks and drops their
    // sender clones; dropping the controller clone afterwards makes the
    // workers exit once the queue is drained.
    for r in state.recorders.borrow_mut().iter_mut() {
        r.stop();
    }
    state.recorders.borrow_mut().clear();
    state.levels.borrow_mut().clear();
    state.chunk_tx.borrow_mut().take();
    state.close_notify();

    state.widgets.stop_btn.set_sensitive(false);
    state.widgets.live_banner.set_title("Finishing transcription…");
    state.widgets.live_banner.set_revealed(true);

    let workers = state.workers.borrow_mut().drain(..).collect::<Vec<_>>();
    let mut meeting = state.session.borrow().clone();
    meeting.duration = duration;
    let draft = state.draft.borrow().clone();
    let cfg = Arc::new(state.config.borrow().clone());
    let sender = state.ui_tx.clone();
    let segs = state.segs.clone();

    std::thread::spawn(move || {
        // Wait for the workers to drain their queue first: the last chunks
        // of the meeting are transcribed after we got here.
        for w in workers {
            let _ = w.join();
        }
        meeting.segments = segs.lock().unwrap().clone();
        let transcript = session::transcript_of(&meeting.segments);
        let mut notes = String::new();
        let mut error = None;
        if !meeting.segments.is_empty() {
            let client = Client::new(&cfg.chat_base(), &cfg.chat_key());
            let system = if cfg.system_prompt.is_empty() {
                llm::SUMMARY_SYSTEM.to_string()
            } else {
                cfg.system_prompt.clone()
            };
            match client.chat(&system, &transcript, &cfg.chat_model) {
                Ok(n) => notes = n,
                Err(e) => error = Some(e),
            }
        }
        // If the final write-up failed but we built a draft during the
        // meeting, keep the draft instead of nothing.
        if error.is_some() && !draft.is_empty() {
            notes = draft;
            error = None;
        }
        meeting.notes = notes.clone();
        meeting.title = extract_title(&notes);
        meeting.save(&cfg);
        let _ = sender.send(UiEvent::Finished {
            meeting: Box::new(meeting),
            error,
        });
    });
}

fn recording_finished(state: &State, meeting: Meeting, error: Option<String>) {
    if let Some(e) = error {
        let msg = format!("Summary failed: {}", e.chars().take(120).collect::<String>());
        toast(state, &msg);
        state.notify(false, "Recording stopped", &msg);
    } else {
        toast(state, "Meeting saved.");
        state.notify(
            false,
            "Recording stopped",
            &format!(
                "{} — notes saved: {}",
                fmt_ts(meeting.duration),
                meeting.display_title()
            ),
        );
    }
    {
        let mut meetings = state.meetings.borrow_mut();
        meetings.push(meeting.clone());
        meetings.sort_by(|a, b| b.start_ts.total_cmp(&a.start_ts));
    }
    refresh_meetings(&state);
    show_document(state, meeting);
    state.widgets.stop_btn.set_sensitive(true);
    state.done.set(true);
}

// --------------------------------------------------------------------- dialogs

fn open_preferences(state: &State) {
    let cfg = state.config.borrow().clone();
    let dialog = adw::PreferencesDialog::new();

    // ---- Transcription ------------------------------------------------
    let stt_group = adw::PreferencesGroup::builder()
        .title("Transcription")
        .description("Speech-to-text on any OpenAI-compatible server")
        .build();
    let stt_url_row = adw::EntryRow::builder()
        .title("Base URL")
        .text(&cfg.stt_base())
        .build();
    let stt_model_row = adw::EntryRow::builder()
        .title("Model")
        .text(&cfg.stt_model)
        .build();
    let stt_key_row = adw::PasswordEntryRow::builder()
        .title("API key")
        .text(&cfg.stt_key())
        .build();
    stt_group.add(&stt_url_row);
    stt_group.add(&stt_model_row);
    stt_group.add(&stt_key_row);
    let stt_page = adw::PreferencesPage::builder()
        .icon_name("audio-input-microphone-symbolic")
        .build();
    stt_page.add(&stt_group);
    dialog.add(&stt_page);

    // ---- Summarization -------------------------------------------------
    let chat_group = adw::PreferencesGroup::builder()
        .title("Summarization")
        .description("Model that turns the transcript into notes; may be a different service")
        .build();
    let chat_url_row = adw::EntryRow::builder()
        .title("Base URL")
        .text(&cfg.chat_base())
        .build();
    let chat_model_row = adw::EntryRow::builder()
        .title("Model")
        .text(&cfg.chat_model)
        .build();
    let chat_key_row = adw::PasswordEntryRow::builder()
        .title("API key")
        .text(&cfg.chat_key())
        .build();
    chat_group.add(&chat_url_row);
    chat_group.add(&chat_model_row);
    chat_group.add(&chat_key_row);

    let prompt_group = adw::PreferencesGroup::builder()
        .title("System prompt")
        .description("Instructions for the summarization model")
        .build();
    let prompt_view = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .left_margin(10)
        .right_margin(10)
        .top_margin(8)
        .bottom_margin(8)
        .build();
    prompt_view
        .buffer()
        .set_text(if cfg.system_prompt.is_empty() {
            llm::SUMMARY_SYSTEM
        } else {
            &cfg.system_prompt
        });
    let prompt_scroll = gtk::ScrolledWindow::builder()
        .child(&prompt_view)
        .min_content_height(120)
        .max_content_height(300)
        .vexpand(false)
        .build();
    let prompt_frame = gtk::Frame::builder()
        .child(&prompt_scroll)
        .margin_start(12)
        .margin_end(12)
        .margin_bottom(12)
        .build();
    prompt_group.add(&prompt_frame);
    let chat_page = adw::PreferencesPage::builder()
        .icon_name("text-x-generic-symbolic")
        .build();
    chat_page.add(&chat_group);
    chat_page.add(&prompt_group);
    dialog.add(&chat_page);

    // ---- Notes ---------------------------------------------------------
    let notes_group = adw::PreferencesGroup::builder()
        .title("Notes")
        .description(&format!(
            "One Markdown folder per meeting. Leave empty for the default: {}",
            config::default_notes_root().display()
        ))
        .build();
    let notes_dir_row = adw::EntryRow::builder()
        .title("Save notes in")
        .text(&cfg.notes_dir)
        .build();
    let notes_pick_btn = gtk::Button::builder()
        .icon_name("folder-open-symbolic")
        .valign(gtk::Align::Center)
        .tooltip_text("Choose a folder…")
        .build();
    {
        let row = notes_dir_row.clone();
        let parent = state.widgets.window.clone();
        notes_pick_btn.connect_clicked(move |_| {
            let row = row.clone();
            let current = row.text().trim().to_string();
            let start = if current.is_empty() {
                config::default_notes_root()
            } else {
                std::path::PathBuf::from(current)
            };
            let chooser = gtk::FileDialog::builder()
                .title("Choose where to save notes")
                .initial_folder(&gio::File::for_path(&start))
                .build();
            chooser.select_folder(
                Some(&parent),
                None::<&gio::Cancellable>,
                move |res| {
                    if let Ok(f) = res {
                        if let Some(p) = f.path() {
                            row.set_text(&p.display().to_string());
                        }
                    }
                },
            );
        });
    }
    notes_dir_row.add_suffix(&notes_pick_btn);
    notes_group.add(&notes_dir_row);
    let notes_page = adw::PreferencesPage::builder()
        .icon_name("folder-symbolic")
        .build();
    notes_page.add(&notes_group);
    dialog.add(&notes_page);

    dialog.connect_closed(glib::clone!(#[strong] state, move |_| {
        let mut cfg = state.config.borrow_mut();
        cfg.stt_base_url = stt_url_row.text().trim().to_string();
        cfg.stt_model = stt_model_row.text().trim().to_string();
        cfg.stt_api_key = stt_key_row.text().trim().to_string();
        cfg.chat_base_url = chat_url_row.text().trim().to_string();
        cfg.chat_model = chat_model_row.text().trim().to_string();
        cfg.chat_api_key = chat_key_row.text().trim().to_string();
        let buf = prompt_view.buffer();
        let (b_start, b_end) = buf.bounds();
        cfg.system_prompt = buf.text(&b_start, &b_end, false).trim().to_string();
        if cfg.system_prompt == llm::SUMMARY_SYSTEM {
            cfg.system_prompt.clear(); // untouched prefill → keep following built-in
        }
        cfg.notes_dir = notes_dir_row.text().trim().to_string();
        cfg.save();
        drop(cfg);
        refresh_meetings(&state); // the notes folder may have just changed
    }));
    dialog.present(Some(&state.widgets.window));
}

fn open_about(state: &State) {
    let about = adw::AboutDialog::builder()
        .application_name("Transcriber")
        .application_icon("audio-input-microphone-symbolic")
        .version(env!("CARGO_PKG_VERSION"))
        .developer_name("Denzil Ferreira")
        .comments("Meeting transcription and notes using PipeWire and any OpenAI-compatible API.")
        .website("https://github.com/denzilferreira/Transcriber")
        .license_type(gtk::License::Apache20)
        .build();
    about.present(Some(&state.widgets.window));
}
