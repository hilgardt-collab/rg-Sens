//! Digital clock displayer - displays time as digital text with optional date, alarm, and timer

use anyhow::Result;
use cairo::Context;
use gtk4::{cairo, prelude::*, DrawingArea, Widget};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::core::{register_animation, ConfigOption, ConfigSchema, Displayer, PanelTransform};
use crate::ui::background::Color;
use crate::ui::pango_text::{pango_show_text, pango_text_extents};
use crate::ui::theme::ComboThemeConfig;

// Re-export digital clock config types from rg-sens-types
pub use rg_sens_types::display_configs::digital_clock::{DigitalClockConfig, DigitalStyle};

/// Digital clock displayer
pub struct ClockDigitalDisplayer {
    id: String,
    name: String,
    data: Arc<Mutex<DisplayData>>,
}

#[derive(Clone)]
struct DisplayData {
    config: DigitalClockConfig,
    /// The panel's resolved theme, pushed as `global_theme`
    theme: ComboThemeConfig,
    time_string: String,
    date_string: String,
    day_name: String,
    timer_display: String,
    timer_state: String,
    alarm_enabled: bool,
    alarm_triggered: bool,
    next_alarm_time: Option<String>, // Next alarm time to display (e.g., "08:30")
    next_alarm_label: Option<String>, // Optional label for next alarm
    second: u32,
    blink_state: bool,
    last_blink_time: Instant, // Track actual time for blink toggle (every 0.5s)
    dirty: bool,              // Flag to indicate data has changed and needs redraw
    transform: PanelTransform,
}

impl ClockDigitalDisplayer {
    pub fn new() -> Self {
        let data = Arc::new(Mutex::new(DisplayData {
            config: DigitalClockConfig::default(),
            theme: ComboThemeConfig::default(),
            time_string: "00:00:00".to_string(),
            date_string: String::new(),
            day_name: String::new(),
            timer_display: String::new(),
            timer_state: "stopped".to_string(),
            alarm_enabled: false,
            alarm_triggered: false,
            next_alarm_time: None,
            next_alarm_label: None,
            second: 0,
            blink_state: true,
            last_blink_time: Instant::now(),
            dirty: true,
            transform: PanelTransform::default(),
        }));

        Self {
            id: "clock_digital".to_string(),
            name: "Digital Clock".to_string(),
            data,
        }
    }
}

impl Default for ClockDigitalDisplayer {
    fn default() -> Self {
        Self::new()
    }
}

impl Displayer for ClockDigitalDisplayer {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn create_widget(&self) -> Widget {
        let drawing_area = DrawingArea::new();
        drawing_area.set_size_request(200, 80);

        let data_clone = self.data.clone();
        drawing_area.set_draw_func(move |_, cr, width, height| {
            let Ok(data) = data_clone.lock() else {
                super::paint_gl_fallback(cr);
                return;
            };
            data.transform.apply(cr, width as f64, height as f64);
            let _ = render_digital_clock(cr, &data, width as f64, height as f64);

            // Flash effect when alarm/timer triggers
            let show_flash =
                (data.alarm_triggered || data.timer_state == "finished") && data.blink_state;
            if show_flash {
                cr.save().ok();
                cr.set_source_rgba(1.0, 0.3, 0.3, 0.2);
                cr.rectangle(0.0, 0.0, width as f64, height as f64);
                cr.fill().ok();
                cr.restore().ok();
            }

            // Bottom-right corner: show timer countdown when running/paused/finished, or icon when idle
            if data.config.show_icon {
                let timer_active = data.timer_state == "running"
                    || data.timer_state == "paused"
                    || data.timer_state == "finished";

                // Get icon config from data.config
                let icon_font = &data.config.icon_font;
                let icon_text = &data.config.icon_text;
                let icon_size_px = data.config.icon_size;
                let icon_bold = data.config.icon_bold;
                let font_weight = if icon_bold {
                    cairo::FontWeight::Bold
                } else {
                    cairo::FontWeight::Normal
                };

                if timer_active && !data.timer_display.is_empty() {
                    // Show countdown timer text
                    cr.save().ok();

                    let font_size = icon_size_px.min(height as f64 * 0.2);

                    let te = pango_text_extents(
                        cr,
                        &data.timer_display,
                        icon_font,
                        cairo::FontSlant::Normal,
                        cairo::FontWeight::Bold,
                        font_size,
                    );
                    let (text_w, text_h) = (te.width().max(50.0), te.height().max(12.0));
                    let text_x = width as f64 - text_w - 6.0;
                    let text_y = height as f64 - 6.0;

                    // Background for readability
                    cr.set_source_rgba(0.0, 0.0, 0.0, 0.6);
                    cr.rectangle(
                        text_x - 4.0,
                        text_y - text_h - 2.0,
                        text_w + 8.0,
                        text_h + 6.0,
                    );
                    cr.fill().ok();

                    // Timer text color based on state
                    if data.timer_state == "finished" {
                        if data.blink_state {
                            cr.set_source_rgba(1.0, 0.3, 0.3, 1.0); // Red when flashing
                        } else {
                            cr.set_source_rgba(1.0, 0.6, 0.3, 1.0); // Orange
                        }
                    } else if data.timer_state == "paused" {
                        cr.set_source_rgba(1.0, 0.9, 0.3, 1.0); // Yellow for paused
                    } else {
                        cr.set_source_rgba(0.3, 1.0, 0.5, 1.0); // Green for running
                    }

                    cr.move_to(text_x, text_y);
                    pango_show_text(
                        cr,
                        &data.timer_display,
                        icon_font,
                        cairo::FontSlant::Normal,
                        cairo::FontWeight::Bold,
                        font_size,
                    );
                    cr.restore().ok();
                } else {
                    // Show icon with optional next alarm time
                    cr.save().ok();

                    let icon_size = icon_size_px.min(height as f64 * 0.25);

                    // Build display text: icon + optional next alarm time
                    let display_text = if let Some(ref next_time) = data.next_alarm_time {
                        if data.alarm_enabled {
                            format!("{} {}", icon_text, next_time)
                        } else {
                            icon_text.clone()
                        }
                    } else {
                        icon_text.clone()
                    };

                    let te = pango_text_extents(
                        cr,
                        &display_text,
                        icon_font,
                        cairo::FontSlant::Normal,
                        font_weight,
                        icon_size,
                    );
                    let (text_w, text_h) = (
                        te.width().max(icon_size * 0.8),
                        te.height().max(icon_size * 0.8),
                    );
                    let text_x = width as f64 - text_w - 6.0;
                    let text_y = height as f64 - 6.0;

                    // Background for readability when showing time
                    if data.next_alarm_time.is_some() && data.alarm_enabled {
                        cr.set_source_rgba(0.0, 0.0, 0.0, 0.5);
                        cr.rectangle(
                            text_x - 4.0,
                            text_y - text_h - 2.0,
                            text_w + 8.0,
                            text_h + 6.0,
                        );
                        cr.fill().ok();
                    }

                    // Color based on state
                    if data.alarm_triggered {
                        if data.blink_state {
                            cr.set_source_rgba(1.0, 0.3, 0.3, 1.0);
                        } else {
                            cr.set_source_rgba(1.0, 0.6, 0.3, 1.0);
                        }
                    } else if data.alarm_enabled {
                        cr.set_source_rgba(0.3, 0.7, 1.0, 1.0); // Blue for alarm enabled
                    } else {
                        cr.set_source_rgba(0.6, 0.6, 0.6, 0.8); // Gray for inactive
                    }

                    cr.move_to(text_x, text_y);
                    pango_show_text(
                        cr,
                        &display_text,
                        icon_font,
                        cairo::FontSlant::Normal,
                        font_weight,
                        icon_size,
                    );
                    cr.restore().ok();
                }
            }
            data.transform.restore(cr);
        });

        // Note: Click handling for alarm/timer icon is done in grid_layout.rs

        // Register with global animation manager for blink effect
        let data_for_animation = self.data.clone();
        register_animation(drawing_area.downgrade(), move || {
            // Use try_lock to avoid blocking UI thread if lock is held
            if let Ok(mut data) = data_for_animation.try_lock() {
                let now = Instant::now();
                let mut redraw = false;

                // Toggle blink state every 500ms using actual time tracking
                // This works correctly regardless of frame rate (60fps or idle mode 4fps)
                if now.duration_since(data.last_blink_time).as_millis() >= 500 {
                    data.last_blink_time = now;
                    data.blink_state = !data.blink_state;

                    // Redraw if blink effect is visible (alarm/timer active or blinking colon)
                    if data.alarm_triggered
                        || data.timer_state == "finished"
                        || data.timer_state == "paused"
                        || data.config.blink_colon
                    {
                        redraw = true;
                    }
                }

                // Check if data was updated (dirty flag)
                if data.dirty {
                    data.dirty = false;
                    redraw = true;
                }

                redraw
            } else {
                false
            }
        });

        drawing_area.upcast()
    }

    fn update_data(&mut self, values: &HashMap<String, Value>) {
        if let Ok(mut data) = self.data.lock() {
            if let Some(time) = values.get("time") {
                if let Some(t) = time.as_str() {
                    data.time_string = t.to_string();
                }
            }

            if let Some(date) = values.get("date") {
                if let Some(d) = date.as_str() {
                    data.date_string = d.to_string();
                }
            }

            if let Some(day) = values.get("day_name") {
                if let Some(d) = day.as_str() {
                    data.day_name = d.to_string();
                }
            }

            if let Some(timer) = values.get("timer_display") {
                if let Some(t) = timer.as_str() {
                    data.timer_display = t.to_string();
                }
            }

            if let Some(state) = values.get("timer_state") {
                if let Some(s) = state.as_str() {
                    data.timer_state = s.to_string();
                }
            }

            if let Some(alarm_en) = values.get("alarm_enabled") {
                data.alarm_enabled = alarm_en.as_bool().unwrap_or(false);
            }

            if let Some(alarm_trig) = values.get("alarm_triggered") {
                data.alarm_triggered = alarm_trig.as_bool().unwrap_or(false);
            }

            // Next alarm information
            if let Some(next_time) = values.get("next_alarm_time") {
                data.next_alarm_time = next_time.as_str().map(|s| s.to_string());
            }
            if let Some(next_label) = values.get("next_alarm_label") {
                data.next_alarm_label = next_label.as_str().map(|s| s.to_string());
            }

            if let Some(sec) = values.get("second") {
                if let Some(s) = sec.as_u64() {
                    data.second = s as u32;
                }
            }

            // Extract transform from values
            data.transform = PanelTransform::from_values(values);

            // Mark as dirty to trigger redraw
            data.dirty = true;
        }
    }

    fn draw(&self, cr: &Context, width: f64, height: f64) -> Result<()> {
        if let Ok(data) = self.data.lock() {
            data.transform.apply(cr, width, height);
            render_digital_clock(cr, &data, width, height)?;
            data.transform.restore(cr);
        }
        Ok(())
    }

    fn config_schema(&self) -> ConfigSchema {
        ConfigSchema {
            options: vec![
                ConfigOption {
                    key: "style".to_string(),
                    name: "Display Style".to_string(),
                    description: "Visual style of the clock".to_string(),
                    value_type: "select".to_string(),
                    default: serde_json::json!("Simple"),
                },
                ConfigOption {
                    key: "show_date".to_string(),
                    name: "Show Date".to_string(),
                    description: "Display the date below time".to_string(),
                    value_type: "boolean".to_string(),
                    default: serde_json::json!(true),
                },
                ConfigOption {
                    key: "show_day_name".to_string(),
                    name: "Show Day Name".to_string(),
                    description: "Display the day of week".to_string(),
                    value_type: "boolean".to_string(),
                    default: serde_json::json!(false),
                },
                ConfigOption {
                    key: "show_timer".to_string(),
                    name: "Show Timer".to_string(),
                    description: "Display the timer".to_string(),
                    value_type: "boolean".to_string(),
                    default: serde_json::json!(false),
                },
                ConfigOption {
                    key: "blink_colon".to_string(),
                    name: "Blinking Colon".to_string(),
                    description: "Blink the colon separator".to_string(),
                    value_type: "boolean".to_string(),
                    default: serde_json::json!(true),
                },
                ConfigOption {
                    key: "time_size".to_string(),
                    name: "Time Font Size".to_string(),
                    description: "Size of the time display".to_string(),
                    value_type: "number".to_string(),
                    default: serde_json::json!(48.0),
                },
            ],
        }
    }

    fn apply_config(&mut self, config: &HashMap<String, Value>) -> Result<()> {
        if let Ok(mut data) = self.data.lock() {
            let themed = super::apply_global_theme(config, |theme: ComboThemeConfig| {
                data.theme = theme;
            });
            if themed {
                data.dirty = true;
            }
            // Check for clock_digital_config (new format from PanelData)
            if let Some(cfg) = config.get("clock_digital_config") {
                if let Ok(new_config) = serde_json::from_value(cfg.clone()) {
                    data.config = new_config;
                    data.dirty = true; // Trigger redraw with new config
                    return Ok(());
                }
            }
            // Fallback: legacy key name
            if let Some(cfg) = config.get("digital_clock_config") {
                if let Ok(new_config) = serde_json::from_value(cfg.clone()) {
                    data.config = new_config;
                    data.dirty = true; // Trigger redraw with new config
                }
            }
        }
        Ok(())
    }

    fn get_typed_config(&self) -> Option<crate::core::DisplayerConfig> {
        if let Ok(data) = self.data.lock() {
            Some(crate::core::DisplayerConfig::ClockDigital(
                data.config.clone(),
            ))
        } else {
            None
        }
    }
}

/// The clock's colours and fonts with theme references resolved.
struct Look {
    time_font: String,
    time_size: f64,
    time_color: Color,
    date_font: String,
    date_size: f64,
    date_color: Color,
    timer_color: Color,
    alarm_color: Color,
}

impl Look {
    fn resolve(config: &DigitalClockConfig, theme: &ComboThemeConfig) -> Self {
        let (time_font, time_size) = config.resolved_time_font(theme);
        let (date_font, date_size) = config.resolved_date_font(theme);
        Self {
            time_font,
            time_size,
            time_color: config.time_color.resolve(theme),
            date_font,
            date_size,
            date_color: config.date_color.resolve(theme),
            timer_color: config.timer_color.resolve(theme),
            alarm_color: config.alarm_color.resolve(theme),
        }
    }
}

fn render_digital_clock(
    cr: &cairo::Context,
    data: &DisplayData,
    width: f64,
    height: f64,
) -> Result<(), cairo::Error> {
    let config = &data.config;
    let look = Look::resolve(config, &data.theme);

    // Calculate layout - center content vertically
    let mut total_height = look.time_size;
    if config.show_date {
        total_height += look.date_size + 5.0;
    }
    if config.show_day_name {
        total_height += look.date_size + 5.0;
    }
    if config.show_timer && !data.timer_display.is_empty() {
        total_height += look.date_size + 5.0;
    }

    let mut y_offset = (height - total_height) / 2.0;

    // Draw time
    cr.save()?;

    // When blinking, the colons are hidden by clipping them out of an otherwise
    // unchanged layout — substituting ' ' for ':' changes glyph advances in
    // proportional fonts and made the digits jitter every blink.
    let hide_colons = config.blink_colon && !data.blink_state;

    let font_weight = if config.time_bold {
        cairo::FontWeight::Bold
    } else {
        cairo::FontWeight::Normal
    };

    let time_slant = if config.time_italic {
        cairo::FontSlant::Italic
    } else {
        cairo::FontSlant::Normal
    };

    match config.style {
        DigitalStyle::Simple => {
            cr.set_source_rgba(
                look.time_color.r,
                look.time_color.g,
                look.time_color.b,
                look.time_color.a,
            );

            let extents = pango_text_extents(
                cr,
                &data.time_string,
                &look.time_font,
                time_slant,
                font_weight,
                look.time_size,
            );
            let x = (width - extents.width()) / 2.0;
            y_offset += look.time_size;
            cr.move_to(x, y_offset);
            show_time_text(
                cr,
                &data.time_string,
                &look.time_font,
                time_slant,
                font_weight,
                look.time_size,
                hide_colons,
            );
        }
        DigitalStyle::Segment | DigitalStyle::LCD => {
            // Draw 7-segment style
            draw_segment_text(
                cr,
                &data.time_string,
                width,
                y_offset,
                config,
                &look,
                hide_colons,
            )?;
            y_offset += look.time_size;
        }
    }

    y_offset += 5.0;

    // Draw date
    if config.show_date && !data.date_string.is_empty() {
        let date_slant = if config.date_italic {
            cairo::FontSlant::Italic
        } else {
            cairo::FontSlant::Normal
        };
        let date_weight = if config.date_bold {
            cairo::FontWeight::Bold
        } else {
            cairo::FontWeight::Normal
        };
        cr.set_source_rgba(
            look.date_color.r,
            look.date_color.g,
            look.date_color.b,
            look.date_color.a,
        );

        let date_text = if config.show_day_name && !data.day_name.is_empty() {
            format!("{}, {}", data.day_name, data.date_string)
        } else {
            data.date_string.clone()
        };

        let extents = pango_text_extents(
            cr,
            &date_text,
            &look.date_font,
            date_slant,
            date_weight,
            look.date_size,
        );
        let x = (width - extents.width()) / 2.0;
        y_offset += look.date_size;
        cr.move_to(x, y_offset);
        pango_show_text(
            cr,
            &date_text,
            &look.date_font,
            date_slant,
            date_weight,
            look.date_size,
        );
        y_offset += 5.0;
    }

    // Draw timer
    if config.show_timer && !data.timer_display.is_empty() && data.timer_state != "stopped" {
        let timer_color = if data.timer_state == "finished" {
            // Blink when finished
            if data.blink_state {
                look.timer_color
            } else {
                Color::new(
                    look.timer_color.r,
                    look.timer_color.g,
                    look.timer_color.b,
                    0.3,
                )
            }
        } else {
            look.timer_color
        };

        cr.set_source_rgba(timer_color.r, timer_color.g, timer_color.b, timer_color.a);

        let timer_text = format!("\u{23f1} {}", data.timer_display);
        let timer_font_size = look.date_size * 1.2;
        let extents = pango_text_extents(
            cr,
            &timer_text,
            &look.time_font,
            cairo::FontSlant::Normal,
            cairo::FontWeight::Bold,
            timer_font_size,
        );
        let x = (width - extents.width()) / 2.0;
        y_offset += timer_font_size;
        cr.move_to(x, y_offset);
        pango_show_text(
            cr,
            &timer_text,
            &look.time_font,
            cairo::FontSlant::Normal,
            cairo::FontWeight::Bold,
            timer_font_size,
        );
    }

    // Draw alarm indicator
    if config.show_alarm_indicator && data.alarm_enabled {
        let alarm_color = if data.alarm_triggered && data.blink_state {
            look.alarm_color
        } else if data.alarm_triggered {
            Color::new(
                look.alarm_color.r * 0.5,
                look.alarm_color.g * 0.5,
                look.alarm_color.b * 0.5,
                look.alarm_color.a,
            )
        } else {
            Color::new(0.5, 0.5, 0.5, 0.5)
        };

        cr.set_source_rgba(alarm_color.r, alarm_color.g, alarm_color.b, alarm_color.a);
        cr.move_to(width - 25.0, 20.0);
        pango_show_text(
            cr,
            "\u{1f514}",
            "Sans",
            cairo::FontSlant::Normal,
            cairo::FontWeight::Normal,
            14.0,
        );
    }

    cr.restore()?;
    Ok(())
}

/// Draw `text` at the current point (baseline-relative, like `pango_show_text`),
/// optionally hiding colon glyphs while preserving their advance.
///
/// The layout always contains the full string including the colons; when
/// `hide_colons` is set the colon glyph columns are clipped out instead of
/// substituting characters, so glyph positions are identical in both blink
/// states (no horizontal jitter in proportional fonts).
fn show_time_text(
    cr: &cairo::Context,
    text: &str,
    family: &str,
    slant: cairo::FontSlant,
    weight: cairo::FontWeight,
    size: f64,
    hide_colons: bool,
) {
    if !hide_colons || !text.contains(':') {
        pango_show_text(cr, text, family, slant, weight, size);
        return;
    }

    // Build a layout with the same font setup as pango_show_text to locate
    // the colon glyph columns.
    let layout = pangocairo::functions::create_layout(cr);
    let mut desc = pango::FontDescription::new();
    desc.set_family(family);
    desc.set_style(match slant {
        cairo::FontSlant::Italic => pango::Style::Italic,
        cairo::FontSlant::Oblique => pango::Style::Oblique,
        _ => pango::Style::Normal,
    });
    desc.set_weight(match weight {
        cairo::FontWeight::Bold => pango::Weight::Bold,
        _ => pango::Weight::Normal,
    });
    desc.set_size((size * pango::SCALE as f64) as i32);
    layout.set_font_description(Some(&desc));
    layout.set_text(text);

    let scale = pango::SCALE as f64;
    let (x, y) = cr.current_point().unwrap_or((0.0, 0.0));

    // Clip to everything except the colon columns (generous vertical bounds)
    let clip_left = x - 4.0 * size;
    let clip_top = y - 4.0 * size;
    let clip_h = 8.0 * size;
    let logical_width = layout.extents().1.width() as f64 / scale;
    let clip_right = x + logical_width + 4.0 * size;

    cr.save().ok();
    let mut left = clip_left;
    for (idx, _) in text.match_indices(':') {
        let pos = layout.index_to_pos(idx as i32);
        let colon_x0 = x + pos.x() as f64 / scale;
        let colon_x1 = colon_x0 + pos.width() as f64 / scale;
        if colon_x0 > left {
            cr.rectangle(left, clip_top, colon_x0 - left, clip_h);
        }
        left = left.max(colon_x1);
    }
    if clip_right > left {
        cr.rectangle(left, clip_top, clip_right - left, clip_h);
    }
    cr.clip();

    // clip() consumed the path and current point — restore the draw position
    cr.move_to(x, y);
    pango_show_text(cr, text, family, slant, weight, size);
    cr.restore().ok();
}

fn draw_segment_text(
    cr: &cairo::Context,
    text: &str,
    width: f64,
    y_offset: f64,
    config: &DigitalClockConfig,
    look: &Look,
    hide_colons: bool,
) -> Result<(), cairo::Error> {
    // For segment style, we use a monospace font with a glow effect
    let time_slant = if config.time_italic {
        cairo::FontSlant::Italic
    } else {
        cairo::FontSlant::Normal
    };
    let time_weight = if config.time_bold {
        cairo::FontWeight::Bold
    } else {
        cairo::FontWeight::Normal
    };

    let extents = pango_text_extents(
        cr,
        text,
        &look.time_font,
        time_slant,
        time_weight,
        look.time_size,
    );
    let x = (width - extents.width()) / 2.0;
    let y = y_offset + look.time_size;

    // Draw background glow for LCD effect: all segments lit, derived from the
    // actual time format (12h "8:88 88" vs 24h "88:88:88" etc.) instead of a
    // hardcoded pattern that misaligns for 12h/AM-PM or HH:MM formats
    if config.style == DigitalStyle::LCD {
        let ghost: String = text
            .chars()
            .map(|c| if c.is_ascii_digit() { '8' } else { c })
            .collect();
        cr.set_source_rgba(
            look.time_color.r * 0.2,
            look.time_color.g * 0.2,
            look.time_color.b * 0.2,
            0.3,
        );
        cr.move_to(x, y);
        pango_show_text(
            cr,
            &ghost,
            &look.time_font,
            time_slant,
            time_weight,
            look.time_size,
        ); // Show all segments dimly
    }

    // Draw glow using cardinal directions only (4 draws instead of 8)
    // This provides a visually similar glow effect with half the rendering cost
    cr.set_source_rgba(look.time_color.r, look.time_color.g, look.time_color.b, 0.3);
    for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
        cr.move_to(x + dx, y + dy);
        show_time_text(
            cr,
            text,
            &look.time_font,
            time_slant,
            time_weight,
            look.time_size,
            hide_colons,
        );
    }

    // Draw main text
    cr.set_source_rgba(
        look.time_color.r,
        look.time_color.g,
        look.time_color.b,
        look.time_color.a,
    );
    cr.move_to(x, y);
    show_time_text(
        cr,
        text,
        &look.time_font,
        time_slant,
        time_weight,
        look.time_size,
        hide_colons,
    );

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pushed_theme_survives_a_config_apply() {
        let mut displayer = ClockDigitalDisplayer::new();
        let mut theme = ComboThemeConfig::default();
        theme.color1 = Color::new(0.1, 0.9, 0.2, 1.0);

        let mut push = HashMap::new();
        push.insert(
            "global_theme".to_string(),
            serde_json::to_value(&theme).unwrap(),
        );
        displayer.apply_config(&push).unwrap();

        let mut commit = HashMap::new();
        commit.insert(
            "clock_digital_config".to_string(),
            serde_json::to_value(DigitalClockConfig::default()).unwrap(),
        );
        displayer.apply_config(&commit).unwrap();

        let data = displayer.data.lock().unwrap();
        let look = Look::resolve(&data.config, &data.theme);
        assert_eq!(look.time_color, theme.color1);
    }
}
