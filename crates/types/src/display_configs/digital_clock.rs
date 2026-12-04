//! Digital clock display configuration types

use serde::{Deserialize, Serialize};

use crate::color::Color;
use crate::theme::{deserialize_color_or_source, ColorSource, ComboThemeConfig, FontSource};

/// Digital clock display style
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Default)]
pub enum DigitalStyle {
    #[serde(rename = "simple")]
    #[default]
    Simple,
    #[serde(rename = "segment")]
    Segment, // 7-segment LED style
    #[serde(rename = "lcd")]
    LCD,
}

/// Digital clock configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DigitalClockConfig {
    #[serde(default)]
    pub style: DigitalStyle,

    // Time display
    #[serde(default = "default_time_font")]
    pub time_font: String,
    #[serde(default = "default_time_size")]
    pub time_size: f64,
    /// Theme or custom font; overrides `time_font`/`time_size` when set
    #[serde(default)]
    pub time_font_source: Option<FontSource>,
    #[serde(
        default = "default_time_color",
        deserialize_with = "deserialize_color_or_source"
    )]
    pub time_color: ColorSource,
    #[serde(default = "default_true")]
    pub time_bold: bool,
    #[serde(default)]
    pub time_italic: bool,

    // Date display
    #[serde(default = "default_true")]
    pub show_date: bool,
    #[serde(default = "default_date_font")]
    pub date_font: String,
    #[serde(default = "default_date_size")]
    pub date_size: f64,
    /// Theme or custom font; overrides `date_font`/`date_size` when set
    #[serde(default)]
    pub date_font_source: Option<FontSource>,
    #[serde(
        default = "default_date_color",
        deserialize_with = "deserialize_color_or_source"
    )]
    pub date_color: ColorSource,
    #[serde(default)]
    pub date_bold: bool,
    #[serde(default)]
    pub date_italic: bool,

    // Day name
    #[serde(default)]
    pub show_day_name: bool,

    // Timer display
    #[serde(default)]
    pub show_timer: bool,
    #[serde(
        default = "default_timer_color",
        deserialize_with = "deserialize_color_or_source"
    )]
    pub timer_color: ColorSource,

    // Alarm indicator
    #[serde(default = "default_true")]
    pub show_alarm_indicator: bool,
    #[serde(
        default = "default_alarm_color",
        deserialize_with = "deserialize_color_or_source"
    )]
    pub alarm_color: ColorSource,

    // Blinking colon
    #[serde(default = "default_true")]
    pub blink_colon: bool,

    // Vertical layout
    #[serde(default)]
    pub vertical_layout: bool,

    // Alarm/Timer icon
    #[serde(default = "default_true")]
    pub show_icon: bool,
    #[serde(default = "default_icon_text")]
    pub icon_text: String,
    #[serde(default = "default_icon_font")]
    pub icon_font: String,
    #[serde(default = "default_icon_size")]
    pub icon_size: f64, // In pixels
    #[serde(default)]
    pub icon_bold: bool,
}

fn default_time_font() -> String {
    "Monospace".to_string()
}

fn default_time_size() -> f64 {
    48.0
}

fn default_time_color() -> ColorSource {
    ColorSource::theme(1)
}

fn default_true() -> bool {
    true
}

fn default_date_font() -> String {
    "Sans".to_string()
}

fn default_date_size() -> f64 {
    16.0
}

fn default_date_color() -> ColorSource {
    ColorSource::theme(2)
}

fn default_timer_color() -> ColorSource {
    ColorSource::custom(Color::new(0.3, 0.8, 0.3, 1.0))
}

fn default_alarm_color() -> ColorSource {
    ColorSource::custom(Color::new(1.0, 0.3, 0.3, 1.0))
}

fn default_icon_text() -> String {
    "\u{23f1}\u{fe0f}".to_string() // stopwatch emoji
}

fn default_icon_font() -> String {
    "Sans".to_string()
}

fn default_icon_size() -> f64 {
    16.0 // In pixels
}

impl Default for DigitalClockConfig {
    fn default() -> Self {
        Self {
            style: DigitalStyle::Simple,
            time_font: default_time_font(),
            time_size: default_time_size(),
            // Monospace by default: a proportional theme font makes the
            // digits shift as the time changes. The theme font is one pick away.
            time_font_source: None,
            time_color: default_time_color(),
            time_bold: true,
            time_italic: false,
            show_date: true,
            date_font: default_date_font(),
            date_size: default_date_size(),
            date_font_source: None,
            date_color: default_date_color(),
            date_bold: false,
            date_italic: false,
            show_day_name: false,
            show_timer: false,
            timer_color: default_timer_color(),
            show_alarm_indicator: true,
            alarm_color: default_alarm_color(),
            blink_colon: true,
            vertical_layout: false,
            show_icon: true,
            icon_text: default_icon_text(),
            icon_font: default_icon_font(),
            icon_size: default_icon_size(),
            icon_bold: false,
        }
    }
}

impl DigitalClockConfig {
    /// The time font (family, size): the theme-or-custom font when set,
    /// otherwise the legacy family and size.
    pub fn resolved_time_font(&self, theme: &ComboThemeConfig) -> (String, f64) {
        match &self.time_font_source {
            Some(source) => source.resolve(theme),
            None => (self.time_font.clone(), self.time_size),
        }
    }

    /// The date font (family, size), resolved like [`Self::resolved_time_font`].
    pub fn resolved_date_font(&self, theme: &ComboThemeConfig) -> (String, f64) {
        match &self.date_font_source {
            Some(source) => source.resolve(theme),
            None => (self.date_font.clone(), self.date_size),
        }
    }
}

impl crate::schema::Schema for DigitalClockConfig {
    fn props() -> Vec<crate::schema::Prop> {
        use crate::schema::{Condition, Prop, PropKind};

        let date = Condition::IsTrue { key: "show_date" };
        let icon = Condition::IsTrue { key: "show_icon" };

        vec![
            // Style
            Prop::new(
                "style",
                "Style",
                PropKind::Enum {
                    options: vec![
                        ("simple", "Simple"),
                        ("segment", "Seven-segment (LED)"),
                        ("lcd", "LCD"),
                    ],
                },
            )
            .section("Style"),
            Prop::new("blink_colon", "Blink the colon", PropKind::Bool).section("Style"),
            // Time
            Prop::new(
                "time_font_source",
                "Font",
                PropKind::Font {
                    legacy: Some(("time_font", "time_size")),
                },
            )
            .section("Time"),
            Prop::new("time_bold", "Bold", PropKind::Bool).section("Time"),
            Prop::new("time_italic", "Italic", PropKind::Bool).section("Time"),
            Prop::new("time_color", "Colour", PropKind::Color).section("Time"),
            // Date
            Prop::new("show_date", "Show date", PropKind::Bool).section("Date"),
            Prop::new("show_day_name", "Show day name", PropKind::Bool).section("Date"),
            Prop::new(
                "date_font_source",
                "Font",
                PropKind::Font {
                    legacy: Some(("date_font", "date_size")),
                },
            )
            .section("Date")
            .visible_when(date.clone()),
            Prop::new("date_bold", "Bold", PropKind::Bool)
                .section("Date")
                .visible_when(date.clone()),
            Prop::new("date_italic", "Italic", PropKind::Bool)
                .section("Date")
                .visible_when(date.clone()),
            Prop::new("date_color", "Colour", PropKind::Color)
                .section("Date")
                .visible_when(date),
            // Timer & alarm
            Prop::new("show_timer", "Show running timer", PropKind::Bool).section("Timer & alarm"),
            Prop::new("timer_color", "Timer colour", PropKind::Color)
                .section("Timer & alarm")
                .visible_when(Condition::IsTrue { key: "show_timer" }),
            Prop::new(
                "show_alarm_indicator",
                "Show alarm indicator",
                PropKind::Bool,
            )
            .section("Timer & alarm"),
            Prop::new("alarm_color", "Alarm colour", PropKind::Color)
                .section("Timer & alarm")
                .visible_when(Condition::IsTrue {
                    key: "show_alarm_indicator",
                }),
            // Icon
            Prop::new("show_icon", "Show alarm/timer icon", PropKind::Bool).section("Icon"),
            Prop::new(
                "icon_text",
                "Icon text",
                PropKind::Text {
                    placeholder: "\u{23f1}\u{fe0f}",
                },
            )
            .section("Icon")
            .visible_when(icon.clone()),
            Prop::new(
                "icon_font",
                "Icon font",
                PropKind::PlainFont {
                    size_key: "icon_size",
                },
            )
            .section("Icon")
            .help("Size in pixels")
            .visible_when(icon.clone()),
            Prop::new("icon_bold", "Bold icon", PropKind::Bool)
                .section("Icon")
                .visible_when(icon),
        ]
    }
}

#[cfg(test)]
mod schema_tests {
    use super::*;
    use crate::schema::{check_props_fit, Schema};

    #[test]
    fn props_fit_the_type() {
        check_props_fit::<DigitalClockConfig>(&DigitalClockConfig::props()).unwrap();
    }

    #[test]
    fn legacy_colours_and_fonts_still_load() {
        let legacy = serde_json::json!({
            "time_font": "Serif",
            "time_size": 30.0,
            "time_color": { "r": 0.1, "g": 0.2, "b": 0.3, "a": 1.0 },
            "date_color": { "r": 0.4, "g": 0.5, "b": 0.6, "a": 1.0 },
        });
        let config: DigitalClockConfig = serde_json::from_value(legacy).unwrap();
        assert_eq!(
            config.time_color,
            ColorSource::custom(Color::new(0.1, 0.2, 0.3, 1.0))
        );
        let theme = ComboThemeConfig::default();
        assert_eq!(
            config.resolved_time_font(&theme),
            ("Serif".to_string(), 30.0)
        );
    }

    #[test]
    fn default_round_trips_through_json() {
        let value = serde_json::to_value(DigitalClockConfig::default()).unwrap();
        let back: DigitalClockConfig = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(back).unwrap(), value);
    }
}
