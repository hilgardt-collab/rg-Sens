//! CSS Template Backend Abstraction
//!
//! This module defines the common interface for CSS Template rendering backends.
//! Currently supports WebKit (via webkit6) and Servo (experimental).

use gtk4::Widget;
use std::sync::{Arc, Mutex};

use crate::ui::css_template_display::{next_theme, CssCycleTheme, CssTemplateDisplayConfig};

/// Backend type enumeration for CSS Template rendering
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendType {
    /// WebKit-based rendering via webkit6 crate
    #[cfg(feature = "webkit")]
    WebKit,
    /// Servo-based rendering (experimental)
    #[cfg(feature = "servo")]
    Servo,
}

impl std::fmt::Display for BackendType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(feature = "webkit")]
            BackendType::WebKit => write!(f, "WebKit"),
            #[cfg(feature = "servo")]
            BackendType::Servo => write!(f, "Servo"),
        }
    }
}

/// Shared data structure for CSS Template displayers
/// This is the common data that both backends need to access
#[derive(Clone)]
pub struct DisplayData {
    pub config: CssTemplateDisplayConfig,
    pub values: std::collections::HashMap<String, serde_json::Value>,
    pub transform: crate::core::PanelTransform,
    pub dirty: bool,
    /// Cached HTML content (transformed and ready to load)
    pub cached_html: Option<String>,
    /// Currently detected placeholders
    pub detected_placeholders: Vec<u32>,
    /// Placeholder hints extracted from template (index -> description)
    pub placeholder_hints: std::collections::HashMap<u32, String>,
    /// Flag to signal that config changed and backend needs reload
    pub config_changed: bool,
    /// Last JavaScript values string sent to backend (for change detection)
    pub last_js_values: String,
    /// Counter for JavaScript update calls (for periodic GC)
    pub js_update_count: u32,
    /// Cached prefix set for O(1) lookups (avoids regenerating prefixes every frame)
    pub cached_prefix_set: std::collections::HashSet<String>,
    /// The bindings of the widgets a custom layout generated; derived from
    /// the template and the config each time the page is built.
    pub layout_mappings: Vec<crate::ui::css_template_display::PlaceholderMapping>,
    /// Where the theme cycle stands. Runtime state only: `config` always
    /// holds what the user saved, never the theme that happens to be up.
    pub cycle: CycleState,
}

/// The theme cycle's position (`CssTemplateDisplayConfig::cycle`).
#[derive(Clone, Default)]
pub struct CycleState {
    /// The theme on show; `None` shows the panel's own template.
    pub shown: Option<CssCycleTheme>,
    /// When the next one is due; `None` while the cycle is off or changes
    /// only when asked.
    pub due: Option<std::time::Instant>,
    /// The user asked for the next theme (the panel menu).
    pub asked: bool,
}

impl DisplayData {
    /// The template file on show: the cycle's, else the panel's own.
    pub fn shown_html(&self) -> &std::path::Path {
        self.cycle
            .shown
            .as_ref()
            .and_then(|t| t.html.as_deref())
            .unwrap_or(&self.config.html_path)
    }

    /// The stylesheet on show. A cycle theme brings its own or none: the
    /// panel's stylesheet belongs to the panel's template.
    pub fn shown_css(&self) -> Option<&std::path::Path> {
        match &self.cycle.shown {
            Some(theme) => theme.css.as_deref(),
            None => self.config.css_path.as_deref(),
        }
    }

    /// The config with the files on show: what every loader reads. The
    /// bindings, options and layout are the panel's own.
    pub fn shown_config(&self) -> CssTemplateDisplayConfig {
        let mut config = self.config.clone();
        if self.cycle.shown.is_some() {
            config.html_path = self.shown_html().to_path_buf();
            config.css_path = self.shown_css().map(|p| p.to_path_buf());
        }
        config
    }

    /// Begin the cycle of the config just applied. With `keep`, a theme
    /// that is still part of the sequence stays up for the rest of its
    /// time, so an unrelated edit does not jump back to the start.
    pub fn restart_cycle(&mut self, keep: bool, now: std::time::Instant) {
        if !self.config.cycle.enabled {
            self.cycle = CycleState::default();
            return;
        }
        let sequence = self.config.cycle.sequence();
        let kept = self
            .cycle
            .shown
            .as_ref()
            .filter(|_| keep)
            .and_then(|shown| sequence.iter().find(|t| t.same_files(shown)))
            .cloned();
        if let Some(theme) = kept {
            self.cycle.shown = Some(theme);
            // a clock that was switched on or off takes effect now
            if self.config.cycle.manual || self.cycle.due.is_none() {
                self.set_due(now);
            }
            return;
        }
        let start = self
            .config
            .cycle
            .start_index(&sequence, &self.config.html_path);
        self.cycle.shown = start.map(|i| sequence[i].clone());
        self.set_due(now);
    }

    /// Ask for the next theme now (the panel menu's Next Theme); the
    /// backend shows it at its next tick. False when the cycle is off.
    pub fn ask_next_theme(&mut self) -> bool {
        self.cycle.asked = self.config.cycle.enabled;
        self.cycle.asked
    }

    fn set_due(&mut self, now: std::time::Instant) {
        if self.config.cycle.manual {
            self.cycle.due = None;
            return;
        }
        let seconds = self
            .cycle
            .shown
            .as_ref()
            .map_or(self.config.cycle.interval(), |t| t.seconds);
        self.cycle.due = Some(now + std::time::Duration::from_secs(seconds as u64));
    }

    /// Move to the next theme once the one on show has had its time, or at
    /// once when it was asked for (which starts the next one's time). True
    /// when another theme is now up; `config_changed` then asks the backend
    /// to load it. The sequence is read from the disk here, once per
    /// change, so files added to a folder join in.
    pub fn advance_cycle(&mut self, now: std::time::Instant) -> bool {
        let asked = std::mem::take(&mut self.cycle.asked);
        if !self.config.cycle.enabled || !(asked || self.cycle.due.is_some_and(|due| now >= due)) {
            return false;
        }
        let sequence = self.config.cycle.sequence();
        let next = next_theme(&sequence, self.cycle.shown.as_ref()).map(|i| sequence[i].clone());
        let changed = match (&self.cycle.shown, &next) {
            (Some(a), Some(b)) => !a.same_files(b),
            (None, None) => false,
            _ => true,
        };
        self.cycle.shown = next;
        self.set_due(now);
        if changed {
            self.cached_html = None;
            self.config_changed = true;
        }
        changed
    }

    /// Derive the custom layout's bindings from the template that is about
    /// to be shown, and keep the values of the slots they read.
    pub fn refresh_layout(&mut self, html: &str) {
        self.layout_mappings =
            crate::ui::css_template_layout::expand_layout(html, &self.config.layout)
                .map(|e| e.mappings)
                .unwrap_or_default();
        let slots: Vec<String> = self
            .layout_mappings
            .iter()
            .map(|m| m.slot_prefix.clone())
            .collect();
        self.cached_prefix_set.extend(slots);
    }
}

impl Default for DisplayData {
    fn default() -> Self {
        use crate::displayers::combo_utils;

        // Pre-generate prefixes once (group1_1 through group10_10 = 100 prefixes)
        // These are generated once and reused for the lifetime of the displayer
        let group_item_counts: Vec<usize> = (0..10).map(|_| 10).collect();
        let prefixes = combo_utils::generate_prefixes(&group_item_counts);
        let cached_prefix_set = prefixes.into_iter().collect();

        Self {
            config: CssTemplateDisplayConfig::default(),
            values: std::collections::HashMap::new(),
            transform: crate::core::PanelTransform::default(),
            dirty: true,
            cached_html: None,
            detected_placeholders: Vec::new(),
            placeholder_hints: std::collections::HashMap::new(),
            config_changed: false,
            last_js_values: String::new(),
            js_update_count: 0,
            cached_prefix_set,
            layout_mappings: Vec::new(),
            cycle: CycleState::default(),
        }
    }
}

/// Trait defining the interface for CSS Template rendering backends
pub trait TemplateBackend: Send + Sync {
    /// Create the GTK widget for this backend
    ///
    /// The backend should set up the rendering context and return a widget
    /// that can be added to the GTK widget tree.
    fn create_widget(&self, data: Arc<Mutex<DisplayData>>) -> Widget;

    /// Get the base URI for loading templates (for resolving relative paths)
    fn get_base_uri(config: &CssTemplateDisplayConfig) -> Option<String> {
        if !config.html_path.as_os_str().is_empty() && config.html_path.exists() {
            if let Some(parent) = config.html_path.parent() {
                return Some(format!("file://{}/", parent.display()));
            }
        }
        None
    }

    /// Load and transform the template HTML
    fn load_template(config: &CssTemplateDisplayConfig) -> Option<String> {
        use crate::ui::css_template_display::build_document;
        use std::fs;

        // Get HTML content (from file or embedded)
        let html_content = if !config.html_path.as_os_str().is_empty() && config.html_path.exists()
        {
            fs::read_to_string(&config.html_path).ok()?
        } else if let Some(ref embedded) = config.embedded_html {
            embedded.clone()
        } else {
            // Default template
            r#"
<!DOCTYPE html>
<html>
<head>
    <style>
        body {
            display: flex;
            align-items: center;
            justify-content: center;
            height: 100vh;
            margin: 0;
            background: transparent;
            font-family: sans-serif;
            color: var(--rg-theme-color1, #fff);
        }
        .container {
            text-align: center;
            padding: 20px;
        }
        .value {
            font-size: 48px;
            font-weight: bold;
        }
        .label {
            font-size: 14px;
            opacity: 0.7;
        }
    </style>
</head>
<body>
    <div class="container">
        <div class="value">{{0}}</div>
        <div class="label">No template loaded</div>
    </div>
</body>
</html>
"#
            .to_string()
        };

        // Get CSS content (from file or embedded)
        let css_content = if let Some(ref css_path) = config.css_path {
            if css_path.exists() {
                fs::read_to_string(css_path).ok()
            } else {
                None
            }
        } else {
            None
        };

        Some(build_document(
            &html_content,
            config,
            css_content.as_deref(),
        ))
    }
}
