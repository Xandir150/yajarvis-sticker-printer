//! The last events, for the panel's «Показать лог» button; the core's own log gets them too.
use std::{collections::VecDeque, sync::Mutex};

/// The core rejects a longer action message.
const PANEL_LIMIT: usize = 500;
type Lines = Mutex<VecDeque<String>>;
static EVENTS: Lines = Mutex::new(VecDeque::new());
/// What the printer itself asks for, for example when its button is held.
static REQUESTS: Lines = Mutex::new(VecDeque::new());

pub fn note(line: String) {
    add(&EVENTS, line);
}

pub fn request(line: String) {
    add(&REQUESTS, line);
}

fn add(lines: &Lines, line: String) {
    eprintln!("{line}");
    let mut lines = lines.lock().unwrap();
    if lines.len() >= 50 {
        lines.pop_front();
    }
    lines.push_back(line);
}

pub fn recent() -> String {
    show(&EVENTS, "Пока пусто: ничего не печатали.")
}

pub fn requests() -> String {
    show(&REQUESTS, "Пока пусто: принтер ничего не просил.")
}

fn show(lines: &Lines, empty: &str) -> String {
    let lines: Vec<String> = lines.lock().unwrap().iter().cloned().collect();
    if lines.is_empty() { empty.into() } else { fit(&lines) }
}

/// As many of the newest lines as the panel takes, oldest first.
fn fit(lines: &[String]) -> String {
    let mut text = String::new();
    for line in lines.iter().rev() {
        let line: String = line.chars().take(PANEL_LIMIT).collect();
        let longer = if text.is_empty() { line } else { format!("{line} • {text}") };
        if longer.chars().count() > PANEL_LIMIT {
            break;
        }
        text = longer;
    }
    text
}

#[test]
fn the_newest_lines_fit_the_panel() {
    let lines: Vec<String> = (0..50).map(|i| format!("строка {i} {}", "я".repeat(60))).collect();
    let text = fit(&lines);
    assert!(text.contains("строка 49 ") && !text.contains("строка 0 ") && text.chars().count() <= PANEL_LIMIT);
    assert_eq!(fit(&["я".repeat(900)]).chars().count(), PANEL_LIMIT);
}
