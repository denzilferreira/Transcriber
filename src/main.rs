mod config;
mod indicator;
mod llm;
mod md;
mod notify;
mod pdf;
mod pipewire;
mod session;
mod ui;

use adw::prelude::*;
use gtk::{glib, gio};

/// Hidden diagnostic mode: record 5 s from the default mic and from the
/// first output-sink monitor, then print the VAD chunks that were detected.
fn capture_test() -> i32 {
    use pipewire::{enumerate_sources, Recorder};
    use std::sync::mpsc;

    let (sources, def_mic, def_sys) = match enumerate_sources() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("pw-dump failed: {e}");
            return 1;
        }
    };
    println!("default mic:    {def_mic}");
    println!("default system: {def_sys}");
    for s in &sources {
        println!("  [{}] {} — {}", s.kind, s.node_id, s.description);
    }
    let sys_id = sources.iter().find(|s| s.kind == "system").map(|s| s.node_id);

    let (tx, rx) = mpsc::channel();
    let mut recs = Vec::new();
    for (label, id) in [("Me", None), ("Them", sys_id)] {
        match Recorder::start(label, id, tx.clone(), 20.0, 300) {
            Ok(r) => recs.push(r),
            Err(e) => {
                eprintln!("could not start {label} recorder: {e}");
                return 1;
            }
        }
    }
    drop(tx);
    println!("recording for 5 s — play some audio…");
    std::thread::sleep(std::time::Duration::from_secs(5));
    for mut r in recs {
        r.stop();
    }
    let mut n = 0;
    while let Ok(chunk) = rx.try_recv() {
        n += 1;
        println!(
            "  chunk #{n} label={} start={:.2}s dur={:.2}s wav={}B",
            chunk.label, chunk.start, chunk.duration, chunk.wav.len()
        );
    }
    if n == 0 {
        println!("  (no speech-level audio detected)");
    }
    0
}

fn main() -> glib::ExitCode {
    if std::env::args().any(|a| a == "--capture-test") {
        std::process::exit(capture_test());
    }
    let app = adw::Application::new(
        Some("io.github.denzilferreira.Transcriber"),
        gio::ApplicationFlags::NON_UNIQUE,
    );
    let smoke = std::env::args().any(|a| a == "--smoke");
    let autotest = std::env::args().any(|a| a == "--autotest");
    app.connect_activate(move |app| ui::build_ui(app, smoke, autotest));
    // GTK would choke on our custom flags, so hide them from its arg parser
    app.run_with_args(&["transcriber"])
}
