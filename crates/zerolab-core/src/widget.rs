//! What every service widget returns: a tile and a detail list. Each widget polls on its own thread.
use crate::http::Http;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    Ok,
    Warn,
    Down,
}

#[derive(Debug, Clone)]
pub struct Line {
    pub text: String,
    pub health: Health,
}

#[derive(Debug, Clone)]
pub struct WidgetState {
    pub health: Health,
    /// The main number of the tile ("42 % blocked").
    pub main: String,
    /// One line under it.
    pub detail: String,
    /// Everything behind the tile.
    pub lines: Vec<Line>,
}

impl WidgetState {
    pub fn down(why: impl Into<String>) -> Self {
        Self { health: Health::Down, main: "down".into(), detail: why.into(), lines: Vec::new() }
    }
}

/// One action a widget exposes (pause blocking, toggle alt speed, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActionInfo {
    pub id: &'static str,
    pub key: char,
    pub label: &'static str,
    /// Ask for a double key press before running it.
    pub confirm: bool,
}

/// Error returned by `perform` when the widget does not allow actions.
pub const ACTIONS_DISABLED: &str = "actions are disabled for this widget (set \"actions\": true)";

pub trait Widget: Send {
    fn name(&self) -> &str;
    fn fetch(&mut self, http: &dyn Http) -> WidgetState;

    /// Actions available on this widget; empty unless the widget allows them.
    fn actions(&self) -> Vec<ActionInfo> {
        vec![]
    }

    /// Run one action by id and return a short message to show.
    fn perform(&mut self, _id: &str, _http: &dyn Http) -> Result<String, String> {
        Err("no action".to_string())
    }
}
