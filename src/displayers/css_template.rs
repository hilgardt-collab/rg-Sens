//! CSS Template Combo Displayer - Renders HTML/CSS templates with pluggable backends
//!
//! This displayer allows users to create custom visualizations using HTML and CSS,
//! with mustache-style enumerated placeholders (`{{0}}`, `{{1}}`, etc.) that are
//! mapped to data sources via the configuration dialog.
//!
//! Backends:
//! - WebKit (default): Full HTML/CSS/JavaScript support via WebKitGTK
//! - Servo (experimental): Rust-native rendering via Servo's embedding API
//!
//! Features:
//! - Full CSS3 support (flexbox, grid, animations, transitions)
//! - Hot-reload when template files change
//! - JavaScript bridge for smooth value updates without re-rendering
//! - Theme color integration via CSS custom properties

use anyhow::Result;
use cairo::Context;
use gtk4::Widget;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::core::{ConfigOption, ConfigSchema, Displayer, PanelTransform};
use crate::displayers::combo_utils;

// Re-export shutdown function from the active backend
#[cfg(feature = "webkit")]
pub use crate::displayers::webkit_backend::shutdown_all;

// Backend abstraction
use crate::displayers::css_template_backend::{BackendType, DisplayData, TemplateBackend};

#[cfg(feature = "webkit")]
use crate::displayers::webkit_backend::WebKitBackend;

#[cfg(feature = "servo")]
use crate::displayers::servo_backend::ServoBackend;

use crate::ui::css_template_display::{
    detect_placeholders, extract_placeholder_hints, CssTemplateDisplayConfig,
};

use rg_sens_types::display_configs::css_template::CSS_CYCLE_NEXT_KEY as NEXT_THEME_KEY;

/// CSS Template Combo Displayer
pub struct CssTemplateDisplayer {
    id: String,
    name: String,
    data: Arc<Mutex<DisplayData>>,
    backend_type: BackendType,
}

impl CssTemplateDisplayer {
    /// Create a new CSS Template displayer with WebKit backend
    #[cfg(feature = "webkit")]
    pub fn with_webkit_backend() -> Self {
        Self {
            id: "css_template".to_string(),
            name: "CSS Template".to_string(),
            data: Arc::new(Mutex::new(DisplayData::default())),
            backend_type: BackendType::WebKit,
        }
    }

    /// Create a new CSS Template displayer with Servo backend
    #[cfg(feature = "servo")]
    pub fn with_servo_backend() -> Self {
        Self {
            id: "css_template".to_string(),
            name: "CSS Template".to_string(),
            data: Arc::new(Mutex::new(DisplayData::default())),
            backend_type: BackendType::Servo,
        }
    }

    /// Create a new CSS Template displayer with the default backend
    /// (WebKit if available, otherwise Servo)
    pub fn new() -> Self {
        #[cfg(feature = "webkit")]
        {
            Self::with_webkit_backend()
        }
        #[cfg(all(feature = "servo", not(feature = "webkit")))]
        {
            Self::with_servo_backend()
        }
        #[cfg(not(any(feature = "webkit", feature = "servo")))]
        {
            compile_error!(
                "CSS Template displayer requires either 'webkit' or 'servo' feature to be enabled"
            );
        }
    }

    /// Get placeholder hints extracted from the current template
    pub fn get_placeholder_hints(&self) -> HashMap<u32, String> {
        if let Ok(data) = self.data.lock() {
            data.placeholder_hints.clone()
        } else {
            HashMap::new()
        }
    }
}

impl Default for CssTemplateDisplayer {
    fn default() -> Self {
        Self::new()
    }
}

impl Displayer for CssTemplateDisplayer {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn create_widget(&self) -> Widget {
        match self.backend_type {
            #[cfg(feature = "webkit")]
            BackendType::WebKit => {
                let backend = WebKitBackend::new();
                backend.create_widget(self.data.clone())
            }
            #[cfg(feature = "servo")]
            BackendType::Servo => {
                let backend = ServoBackend::new();
                backend.create_widget(self.data.clone())
            }
        }
    }

    fn update_data(&mut self, data: &HashMap<String, Value>) {
        // Blocking lock per project rule: draw/update paths use lock() —
        // try_lock here silently dropped the whole update on contention
        if let Ok(mut display_data) = self.data.lock() {
            let mut values = std::mem::take(&mut display_data.values);
            combo_utils::filter_values_with_owned_prefix_set(
                data,
                &display_data.cached_prefix_set,
                &mut values,
            );
            display_data.values = values;
            display_data.transform = PanelTransform::from_values(data);
            display_data.dirty = true;
        }
    }

    fn draw(&self, _cr: &Context, _width: f64, _height: f64) -> Result<()> {
        // Backend handles its own drawing
        Ok(())
    }

    fn config_schema(&self) -> ConfigSchema {
        ConfigSchema {
            options: vec![
                ConfigOption {
                    key: "html_path".to_string(),
                    name: "HTML Template".to_string(),
                    description: "Path to the HTML template file".to_string(),
                    value_type: "file".to_string(),
                    default: serde_json::json!(""),
                },
                ConfigOption {
                    key: "css_path".to_string(),
                    name: "CSS File".to_string(),
                    description: "Optional path to external CSS file".to_string(),
                    value_type: "file".to_string(),
                    default: serde_json::json!(null),
                },
                ConfigOption {
                    key: "hot_reload".to_string(),
                    name: "Hot Reload".to_string(),
                    description: "Automatically reload when files change".to_string(),
                    value_type: "boolean".to_string(),
                    default: serde_json::json!(true),
                },
            ],
        }
    }

    fn apply_config(&mut self, config: &HashMap<String, Value>) -> Result<()> {
        // The panel menu's Next Theme: a command, not a setting.
        if config.get(NEXT_THEME_KEY).is_some() {
            if let Ok(mut display_data) = self.data.lock() {
                display_data.ask_next_theme();
            }
            return Ok(());
        }

        // Check for full config first
        if let Some(config_value) = config.get("css_template_config") {
            if let Ok(css_config) =
                serde_json::from_value::<CssTemplateDisplayConfig>(config_value.clone())
            {
                if let Ok(mut display_data) = self.data.lock() {
                    // The same config again (a resize or any other edit in
                    // Panel Properties re-applies the whole panel): keep the
                    // page. Reloading it blanks the panel for a second or two
                    // and drops what the page has collected. With hot reload
                    // off an apply is the only way to pick up an edited
                    // template file, so that case still reloads.
                    if css_config.hot_reload
                        && serde_json::to_value(&display_data.config).ok()
                            == serde_json::to_value(&css_config).ok()
                    {
                        return Ok(());
                    }
                    // An edit that leaves the cycle alone keeps the theme
                    // that is up.
                    let keep = display_data.config.cycle.same_sequence(&css_config.cycle)
                        && display_data.config.html_path == css_config.html_path;
                    display_data.config = css_config;
                    display_data.restart_cycle(keep, std::time::Instant::now());
                    // Keep exactly the slots the mappings read. The default
                    // set stops at 10 items per group, which silently dropped
                    // every later item of a larger group.
                    if !display_data.config.mappings.is_empty() {
                        display_data.cached_prefix_set = display_data
                            .config
                            .mappings
                            .iter()
                            .filter(|m| !m.slot_prefix.is_empty())
                            .map(|m| m.slot_prefix.clone())
                            .collect();
                    }
                    display_data.cached_html = None;
                    display_data.config_changed = true;

                    // Detect placeholders and extract hints from the template
                    let html_content = if !display_data.config.html_path.as_os_str().is_empty()
                        && display_data.config.html_path.exists()
                    {
                        fs::read_to_string(&display_data.config.html_path).ok()
                    } else {
                        display_data.config.embedded_html.clone()
                    };

                    if let Some(ref html) = html_content {
                        display_data.detected_placeholders = detect_placeholders(html);
                        display_data.placeholder_hints = extract_placeholder_hints(html);
                        display_data.refresh_layout(html);
                    }
                    // The hints above are the panel's own template's, for
                    // the dialog; the layout's bindings are derived from
                    // the template on show.
                    if display_data.cycle.shown.is_some() {
                        if let Ok(html) = fs::read_to_string(display_data.shown_html()) {
                            display_data.refresh_layout(&html);
                        }
                    }
                }
                return Ok(());
            }
        }

        // Apply individual settings
        if let Ok(mut display_data) = self.data.lock() {
            if let Some(path) = config.get("html_path").and_then(|v| v.as_str()) {
                display_data.config.html_path = PathBuf::from(path);
                display_data.cached_html = None;
                display_data.config_changed = true;
            }

            if let Some(path) = config.get("css_path").and_then(|v| v.as_str()) {
                display_data.config.css_path = Some(PathBuf::from(path));
                display_data.cached_html = None;
                display_data.config_changed = true;
            }

            if let Some(hot_reload) = config.get("hot_reload").and_then(|v| v.as_bool()) {
                display_data.config.hot_reload = hot_reload;
            }
        }

        Ok(())
    }

    fn needs_redraw(&self) -> bool {
        self.data.try_lock().map(|d| d.dirty).unwrap_or(true)
    }

    fn get_typed_config(&self) -> Option<crate::core::DisplayerConfig> {
        if let Ok(display_data) = self.data.try_lock() {
            Some(crate::core::DisplayerConfig::CssTemplate(
                display_data.config.clone(),
            ))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Re-applying an identical config (what a panel resize in Panel
    /// Properties does) must not ask the backend to reload the page; a real
    /// change, or hot reload being off, still does.
    #[test]
    fn an_unchanged_config_does_not_reload_the_page() {
        let mut displayer = CssTemplateDisplayer::new();
        let reload_pending = |d: &CssTemplateDisplayer| d.data.lock().unwrap().config_changed;
        let clear = |d: &CssTemplateDisplayer| d.data.lock().unwrap().config_changed = false;
        let config = |value: Value| HashMap::from([("css_template_config".to_string(), value)]);

        let first = config(json!({"embedded_html": "<p>{{0}}</p>", "hot_reload": true}));
        displayer.apply_config(&first).unwrap();
        assert!(reload_pending(&displayer));
        clear(&displayer);

        displayer.apply_config(&first).unwrap();
        assert!(!reload_pending(&displayer), "same config: the page stays");

        let edited = config(json!({"embedded_html": "<b>{{0}}</b>", "hot_reload": true}));
        displayer.apply_config(&edited).unwrap();
        assert!(reload_pending(&displayer), "a changed config reloads");
        clear(&displayer);

        let manual = config(json!({"embedded_html": "<b>{{0}}</b>", "hot_reload": false}));
        displayer.apply_config(&manual).unwrap();
        clear(&displayer);
        displayer.apply_config(&manual).unwrap();
        assert!(reload_pending(&displayer), "hot reload off: apply reloads");
    }

    /// A cycle step changes what is shown, never what is saved: the config
    /// read back is the one applied, and applying it again neither reloads
    /// the page nor returns to the first theme.
    #[test]
    fn a_cycle_step_leaves_the_saved_config_alone() {
        use std::time::{Duration, Instant};
        let dir = std::env::temp_dir().join(format!("rg-sens-cycle-step-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for name in ["a.html", "b.html", "b.css"] {
            fs::write(dir.join(name), "<p>{{0}}</p>").unwrap();
        }
        let saved = json!({
            "html_path": dir.join("a.html"),
            "hot_reload": true,
            "cycle": {"enabled": true, "whole_directory": true, "directory": dir, "interval_secs": 10},
        });
        let config = HashMap::from([("css_template_config".to_string(), saved)]);
        let mut displayer = CssTemplateDisplayer::new();
        displayer.apply_config(&config).unwrap();
        let typed = |d: &CssTemplateDisplayer| match d.get_typed_config() {
            Some(crate::core::DisplayerConfig::CssTemplate(c)) => serde_json::to_value(c).unwrap(),
            _ => panic!("no config"),
        };
        let before = typed(&displayer);
        {
            let mut data = displayer.data.lock().unwrap();
            assert_eq!(data.shown_html(), dir.join("a.html"), "starts at its own template");
            data.config_changed = false;
            let now = Instant::now();
            assert!(!data.advance_cycle(now + Duration::from_secs(5)), "not due yet");
            assert!(data.advance_cycle(now + Duration::from_secs(11)));
            assert!(data.config_changed, "the backend is asked to load it");
            assert_eq!(data.shown_html(), dir.join("b.html"));
            assert_eq!(data.shown_css(), Some(dir.join("b.css").as_path()));
            assert_eq!(data.shown_config().css_path, Some(dir.join("b.css")));
            data.config_changed = false;
        }
        assert_eq!(typed(&displayer), before, "the saved config is untouched");
        displayer.apply_config(&config).unwrap();
        {
            let data = displayer.data.lock().unwrap();
            assert!(!data.config_changed, "same config: no reload");
            assert_eq!(data.shown_html(), dir.join("b.html"), "and the theme stays up");
        }

        // Next Theme from the menu: at once, whatever the clock says, and
        // still nothing saved.
        let next = HashMap::from([(NEXT_THEME_KEY.to_string(), json!(true))]);
        displayer.apply_config(&next).unwrap();
        {
            let mut data = displayer.data.lock().unwrap();
            assert!(data.advance_cycle(Instant::now()));
            assert_eq!(data.shown_html(), dir.join("a.html"), "round again");
            assert!(!data.advance_cycle(Instant::now()), "asked once, moved once");
            data.config_changed = false;
        }
        assert_eq!(typed(&displayer), before);

        // A new transition or timing is not a new cycle: the theme stays.
        // With the clock off only Next Theme moves on.
        displayer.apply_config(&next).unwrap();
        displayer.data.lock().unwrap().advance_cycle(Instant::now());
        let mut manual = config.clone();
        manual.get_mut("css_template_config").unwrap()["cycle"]["manual"] = json!(true);
        manual.get_mut("css_template_config").unwrap()["cycle"]["transition"] = json!("iris");
        displayer.apply_config(&manual).unwrap();
        let mut data = displayer.data.lock().unwrap();
        assert_eq!(data.shown_html(), dir.join("b.html"));
        assert!(!data.advance_cycle(Instant::now() + Duration::from_secs(3600)));
        assert!(data.ask_next_theme());
        assert!(data.advance_cycle(Instant::now()));
        assert_eq!(data.shown_html(), dir.join("a.html"));
        drop(data);
        let _ = fs::remove_dir_all(&dir);
    }
}
