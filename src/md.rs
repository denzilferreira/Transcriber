//! Render a safe Markdown subset as Pango markup.

use gtk::glib;
use regex::Regex;
use std::sync::OnceLock;

fn re(pattern: &str) -> &'static Regex {
    static HEADINGS: OnceLock<Regex> = OnceLock::new();
    static CHECKBOX: OnceLock<Regex> = OnceLock::new();
    static CHECKED: OnceLock<Regex> = OnceLock::new();
    static BULLET: OnceLock<Regex> = OnceLock::new();
    static BOLD: OnceLock<Regex> = OnceLock::new();
    static CODE: OnceLock<Regex> = OnceLock::new();

    let lock = match pattern {
        r"^#{1,6}\s+" => &HEADINGS,
        r"^\s*[-*]\s+\[[ xX]\]\s+" => &CHECKBOX,
        r"^\s*[-*]\s+\[[xX]\]" => &CHECKED,
        r"^\s*[-*]\s+" => &BULLET,
        r"\*\*(.+?)\*\*" => &BOLD,
        _ => &CODE,
    };
    lock.get_or_init(|| Regex::new(pattern).unwrap())
}

pub fn md_to_pango(md: &str) -> String {
    let mut out = Vec::new();
    for line in md.lines() {
        let mut text: String = glib::markup_escape_text(line).into();
        if re(r"^#{1,6}\s+").is_match(line) {
            text = re(r"^#{1,6}\s+").replace(&text, "").into_owned();
            text = format!("<span size=\"larger\"><b>{text}</b></span>");
        } else if re(r"^\s*[-*]\s+\[[ xX]\]\s+").is_match(line) {
            let mark = if re(r"^\s*[-*]\s+\[[xX]\]").is_match(line) {
                "☑"
            } else {
                "☐"
            };
            text = re(r"^\s*[-*]\s+\[[ xX]\]\s+")
                .replace(&text, format!("{mark}  "))
                .into_owned();
        } else if re(r"^\s*[-*]\s+").is_match(line) {
            text = re(r"^\s*[-*]\s+").replace(&text, "•  ").into_owned();
        }
        text = re(r"\*\*(.+?)\*\*")
            .replace_all(&text, "<b>$1</b>")
            .into_owned();
        text = re("`([^`]+)`")
            .replace_all(&text, "<tt>$1</tt>")
            .into_owned();
        out.push(text);
    }
    out.join("\n")
}
