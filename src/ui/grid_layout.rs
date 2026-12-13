//! Grid layout manager for panels with advanced features

use crate::config::AppConfig;
use crate::core::{Panel, PanelData, PanelGeometry};
use crate::ui::grid_resize::{self, Edges};
use crate::ui::pango_text::pango_show_text;
use gtk4::gdk::ModifierType;
use gtk4::{
    prelude::*, DrawingArea, Fixed, Frame, GestureClick, GestureDrag, Overlay, PopoverMenu, Widget,
};
use log::info;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use tokio::sync::RwLock;

// Import show_panel_properties_dialog from extracted module

/// Source-specific config keys that should be filtered out when copying panel styles.
/// These keys contain data source configuration, not visual styling.
const SOURCE_CONFIG_KEYS: &[&str] = &[
    "cpu_config",
    "gpu_config",
    "memory_config",
    "disk_config",
    "clock_config",
    "combo_config",
    "system_temp_config",
    "fan_speed_config",
    "test_config",
    "static_text_config",
    "uptime_config",
    "network_config",
    "claude_config",
];

/// Filter out source-specific config keys from a panel config.
/// Used when copying/pasting panel styles to preserve only visual settings.
pub(crate) fn filter_source_config_keys(config: &mut HashMap<String, serde_json::Value>) {
    for key in SOURCE_CONFIG_KEYS {
        config.remove(*key);
    }
}

/// Remove all event controllers from a widget to prevent memory leaks.
/// This should be called before removing a widget from the container.
fn cleanup_widget_controllers(widget: &impl IsA<Widget>) {
    let widget_ref = widget.as_ref();

    // Remove the action group to drop closure references
    widget_ref.insert_action_group("panel", None::<&gtk4::gio::ActionGroup>);

    // Get list of all controllers and remove them
    let controllers = widget_ref.observe_controllers();
    let n = controllers.n_items();

    // Collect controllers first to avoid modifying while iterating
    let mut to_remove = Vec::new();
    for i in 0..n {
        if let Some(obj) = controllers.item(i) {
            if let Ok(controller) = obj.downcast::<gtk4::EventController>() {
                to_remove.push(controller);
            }
        }
    }

    // Now remove all collected controllers
    for controller in to_remove {
        widget_ref.remove_controller(&controller);
    }
}

/// Create the standard panel context menu model.
/// Returns a Menu with Properties, Copy/Paste Style, Save to File, and Delete sections.
pub(crate) fn create_panel_context_menu() -> gtk4::gio::Menu {
    use gtk4::gio;

    let menu = gio::Menu::new();

    // Section 1: Properties
    let section1 = gio::Menu::new();
    section1.append(Some("Properties..."), Some("panel.properties"));
    menu.append_section(None, &section1);

    // A CSS Template panel that cycles through themes: on to the next one.
    // Hidden for every other panel (`add_next_theme_action` disables it).
    let cycle_section = gio::Menu::new();
    let next_theme = gio::MenuItem::new(Some("Next Theme"), Some("panel.next_theme"));
    next_theme.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
    cycle_section.append_item(&next_theme);
    menu.append_section(None, &cycle_section);

    // Section 2: Copy/Paste Style
    let section2 = gio::Menu::new();
    section2.append(Some("Copy Style"), Some("panel.copy_style"));
    section2.append(Some("Paste Style"), Some("panel.paste_style"));
    section2.append(
        Some("Set as Default Style"),
        Some("panel.set_default_style"),
    );
    menu.append_section(None, &section2);

    // Section 3: Save to File
    let section3 = gio::Menu::new();
    section3.append(Some("Save Panel to File..."), Some("panel.save_to_file"));
    menu.append_section(None, &section3);

    // Section 4: Delete
    let section4 = gio::Menu::new();
    section4.append(Some("Delete"), Some("panel.delete"));
    menu.append_section(None, &section4);

    menu
}

/// Whether `panel` shows a CSS Template that cycles through themes.
fn panel_cycles_themes(panel: &Arc<RwLock<Panel>>) -> bool {
    matches!(
        panel.blocking_read().displayer.get_typed_config(),
        Some(crate::core::DisplayerConfig::CssTemplate(config)) if config.cycle.enabled
    )
}

/// The menu's Next Theme action, for all three places a panel's menu is
/// built. It holds the panel, not its displayer, so it survives a displayer
/// swap; it is enabled (and its item shown) only while the panel cycles
/// through CSS themes, which is looked up each time the menu opens.
pub(crate) fn add_next_theme_action(
    action_group: &gtk4::gio::SimpleActionGroup,
    popover: &PopoverMenu,
    panel: &Arc<RwLock<Panel>>,
) {
    let action = gtk4::gio::SimpleAction::new("next_theme", None);
    // Off until the menu opens: the panel may be locked by whoever is
    // building this menu.
    action.set_enabled(false);
    let for_activate = panel.clone();
    action.connect_activate(move |_, _| {
        let command = HashMap::from([(
            rg_sens_types::display_configs::css_template::CSS_CYCLE_NEXT_KEY.to_string(),
            serde_json::Value::Bool(true),
        )]);
        if let Err(e) = for_activate.blocking_write().displayer.apply_config(&command) {
            log::warn!("Next Theme failed: {e}");
        }
    });
    action_group.add_action(&action);
    let for_show = panel.clone();
    popover.connect_show(move |_| action.set_enabled(panel_cycles_themes(&for_show)));
}

thread_local! {
    /// One CssProvider per panel for the corner-radius clip class.
    /// Updated in place on radius changes instead of registering a new
    /// provider per Apply (providers were previously never removed and
    /// accumulated for the app lifetime).
    static PANEL_RADIUS_PROVIDERS: RefCell<HashMap<String, gtk4::CssProvider>> =
        RefCell::new(HashMap::new());

    /// Panel IDs that currently have a live indicator-background refresh timer.
    /// Keeps ensure_indicator_background_timer() idempotent.
    static INDICATOR_TIMER_PANELS: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

/// Apply (or update) the widget-level corner-radius CSS clip for a panel's frame.
///
/// Shared by panel creation, all copy paths, and the properties-dialog Apply
/// path so the clip behavior can't drift between them. Maintains a single
/// CssProvider per panel, updating its CSS in place; a radius of 0 removes the
/// class and clears the provider's CSS.
pub(crate) fn apply_corner_radius_css(frame: &Frame, panel_id: &str, radius: f64) {
    let css_class = format!("panel-radius-{}", panel_id.replace('-', "_"));
    PANEL_RADIUS_PROVIDERS.with(|providers| {
        let mut providers = providers.borrow_mut();
        if radius > 0.0 {
            let provider = providers.entry(panel_id.to_string()).or_insert_with(|| {
                let provider = gtk4::CssProvider::new();
                gtk4::style_context_add_provider_for_display(
                    &frame.display(),
                    &provider,
                    gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
                );
                provider
            });
            frame.add_css_class(&css_class);
            provider.load_from_data(&format!(
                ".{} {{ border-radius: {}px; overflow: hidden; }}",
                css_class, radius
            ));
        } else {
            frame.remove_css_class(&css_class);
            if let Some(provider) = providers.get(panel_id) {
                provider.load_from_data("");
            }
        }
    });
}

/// Remove a panel's corner-radius provider from the display (panel deleted).
pub(crate) fn remove_corner_radius_css(panel_id: &str) {
    let provider = PANEL_RADIUS_PROVIDERS.with(|providers| providers.borrow_mut().remove(panel_id));
    if let Some(provider) = provider {
        if let Some(display) = gtk4::gdk::Display::default() {
            gtk4::style_context_remove_provider_for_display(&display, &provider);
        }
    }
}

/// Attach the alarm/timer click handler used by clock displayers.
///
/// No-op for non-clock displayers. Shared by add_panel, the copy paths, and
/// the displayer-swap path in `apply_panel_data` so a panel swapped or
/// copied to clock_analog/clock_digital can open the AlarmTimerDialog and
/// dismiss ringing alarms just like a freshly created one.
pub(crate) fn attach_clock_click_handler(
    widget: &Widget,
    panel: &Arc<RwLock<Panel>>,
    displayer_id: &str,
) {
    if displayer_id != "clock_analog" && displayer_id != "clock_digital" {
        return;
    }

    let gesture = gtk4::GestureClick::new();
    gesture.set_button(1); // Left click only - don't interfere with right-click context menu
    let panel_for_click = panel.clone();
    gesture.connect_released(move |gesture, _, click_x, click_y| {
        if let Some(widget) = gesture.widget() {
            // First check if any alarm is triggered or timer is finished - if so, clicking anywhere dismisses it
            // Use global timer manager for accurate state
            let (alarm_triggered, timer_finished) = {
                if let Ok(manager) = crate::core::global_timer_manager().read() {
                    (manager.any_alarm_triggered(), manager.any_timer_finished())
                } else {
                    (false, false)
                }
            };

            if alarm_triggered || timer_finished {
                // Click anywhere dismisses all triggered alarms and finished timers
                // Also stop any playing sounds
                crate::core::stop_all_sounds();
                if let Ok(mut manager) = crate::core::global_timer_manager().write() {
                    if alarm_triggered {
                        manager.dismiss_all_alarms();
                    }
                    if timer_finished {
                        manager.dismiss_finished_timers();
                    }
                }
                return; // Don't open dialog when dismissing
            }

            // Check if click is on the icon - only open dialog if clicked on icon
            let on_icon = if let Ok(panel_guard) = panel_for_click.try_read() {
                if let Some((ix, iy, iw, ih)) = panel_guard.displayer.get_icon_bounds() {
                    click_x >= ix && click_x <= ix + iw && click_y >= iy && click_y <= iy + ih
                } else {
                    // No icon bounds means no icon shown, allow click anywhere
                    true
                }
            } else {
                true // Couldn't read panel, allow click
            };

            if on_icon {
                let window = widget
                    .root()
                    .and_then(|r| r.downcast::<gtk4::Window>().ok());

                crate::ui::AlarmTimerDialog::show(window.as_ref());
            }
        }
    });
    widget.add_controller(gesture);
}

/// Ensure the 500ms indicator-background refresh timer is running for a panel.
///
/// No-op if the panel's background isn't indicator-type, or if a timer is
/// already live for this panel (idempotent). The timer self-terminates when
/// the widget is destroyed/orphaned or the background type changes away, at
/// which point it deregisters itself so a later call can restart it.
///
/// Shared by add_panel, all copy paths, and the properties-dialog Apply path
/// (which previously never (re)created the timer, leaving indicator
/// backgrounds static).
pub(crate) fn ensure_indicator_background_timer(
    panel: &Arc<RwLock<Panel>>,
    background_area: &DrawingArea,
) {
    let (panel_id, is_indicator_bg) = {
        let guard = panel.blocking_read();
        (guard.id.clone(), guard.background.background.is_indicator())
    };
    if !is_indicator_bg {
        return;
    }

    // Idempotent: don't start a second timer for the same panel
    let inserted = INDICATOR_TIMER_PANELS.with(|set| set.borrow_mut().insert(panel_id.clone()));
    if !inserted {
        return;
    }

    let panel_for_bg_timer = panel.clone();
    let background_area_weak_timer = background_area.downgrade();
    let last_indicator_value: Rc<RefCell<Option<f64>>> = Rc::new(RefCell::new(None));
    gtk4::glib::timeout_add_local(std::time::Duration::from_millis(500), move || {
        let deregister = || {
            INDICATOR_TIMER_PANELS.with(|set| {
                set.borrow_mut().remove(&panel_id);
            });
        };

        // Stop if background area is gone (panel deleted)
        let Some(bg_area) = background_area_weak_timer.upgrade() else {
            log::debug!("Indicator background timer stopping: widget destroyed");
            deregister();
            return gtk4::glib::ControlFlow::Break;
        };

        // Stop if widget is orphaned (removed from widget tree but not destroyed)
        // This prevents memory leaks when panels are replaced
        if bg_area.root().is_none() {
            log::debug!("Indicator background timer stopping: widget orphaned");
            deregister();
            return gtk4::glib::ControlFlow::Break;
        }

        // Check if panel background is still indicator type and value changed
        if let Ok(panel_guard) = panel_for_bg_timer.try_read() {
            if let crate::ui::BackgroundType::Indicator(ref indicator) =
                panel_guard.background.background
            {
                // Get current value from source (not config - config stores source settings, not values)
                let source_values = panel_guard.source.get_values();
                let current_value = if !indicator.value_field.is_empty() {
                    source_values
                        .get(&indicator.value_field)
                        .and_then(|v| v.as_f64())
                } else {
                    Some(indicator.static_value)
                };

                // Only redraw if value changed
                let mut last_val = last_indicator_value.borrow_mut();
                if *last_val != current_value {
                    *last_val = current_value;
                    bg_area.queue_draw();
                }
            } else {
                // Background type changed from indicator to something else, stop timer
                log::debug!("Indicator background timer stopping: background type changed");
                deregister();
                return gtk4::glib::ControlFlow::Break;
            }
        }
        gtk4::glib::ControlFlow::Continue
    });
}

/// Grid configuration
#[derive(Debug, Clone, Copy)]
pub struct GridConfig {
    pub rows: u32,
    pub columns: u32,
    pub cell_width: i32,
    pub cell_height: i32,
    pub spacing: i32,
}

impl Default for GridConfig {
    fn default() -> Self {
        Self {
            rows: 4,
            columns: 4,
            cell_width: 16,
            cell_height: 16,
            spacing: 3,
        }
    }
}

/// Panel state tracking
pub(crate) struct PanelState {
    pub(crate) widget: Widget,
    pub(crate) frame: Frame,
    pub(crate) panel: Arc<RwLock<Panel>>,
    pub(crate) selected: bool,
    pub(crate) background_area: DrawingArea,
    pub(crate) context_popover: Option<gtk4::PopoverMenu>,
}

/// Callback type for borderless window move/resize
/// Returns true if the event was handled (gesture should be claimed), false otherwise
pub type BorderlessDragCallback = Box<dyn Fn(&gtk4::GestureDrag, f64, f64) -> bool>;

/// Grid layout manager
///
/// Manages multiple panels with drag-and-drop, collision detection, and multi-select.
pub struct GridLayout {
    config: Rc<RefCell<GridConfig>>,
    overlay: Overlay,
    container: Fixed,
    drop_zone_layer: DrawingArea,
    panels: Rc<RefCell<Vec<Arc<RwLock<Panel>>>>>,
    panel_states: Rc<RefCell<HashMap<String, PanelState>>>,
    selected_panels: Rc<RefCell<HashSet<String>>>,
    occupied_cells: Rc<RefCell<HashSet<(u32, u32)>>>,
    drag_preview_cells: Rc<RefCell<Vec<(u32, u32, u32, u32)>>>, // (x, y, width, height) for each panel
    is_dragging: Rc<RefCell<bool>>,
    /// The cells of the panel being resized: they are in `occupied_cells`
    /// and must not turn its own preview red.
    resize_origin: Rc<RefCell<Option<PanelGeometry>>>,
    selection_box: Rc<RefCell<Option<(f64, f64, f64, f64)>>>,
    on_change: Rc<RefCell<Option<Box<dyn Fn()>>>>,
    /// Callback for borderless window drag (move/resize)
    /// If set and returns true, the drag gesture is claimed for window operations
    on_borderless_drag: Rc<RefCell<Option<BorderlessDragCallback>>>,
    /// Viewport (window) dimensions for auto-scroll boundary visualization
    viewport_size: Rc<RefCell<(i32, i32)>>,
    /// Application config for accessing global theme
    app_config: Rc<RefCell<AppConfig>>,
    /// Weak self-reference so dialogs opened from panel actions can call
    /// back into the grid (set by main after wrapping in `Rc<RefCell>`).
    self_weak: Option<Weak<RefCell<GridLayout>>>,
}

thread_local! {
    /// The main grid, published by `set_self_weak`, so dialogs opened from
    /// any of the panel-menu construction paths can reach it without each
    /// path threading a handle through its closures.
    static GRID_WEAK: RefCell<Option<Weak<RefCell<GridLayout>>>> = const { RefCell::new(None) };
}

/// Weak handle to the main grid (`None` before the main window exists).
pub fn grid_weak() -> Option<Weak<RefCell<GridLayout>>> {
    GRID_WEAK.with(|g| g.borrow().clone())
}

/// What [`GridLayout::apply_panel_data`] did.
#[derive(Debug, Default, Clone, Copy)]
pub struct ApplyOutcome {
    /// The requested size collided with another panel and was kept as before;
    /// every other change was still applied.
    pub size_reverted: bool,
    /// The displayer type changed and its widget was swapped in the grid.
    pub displayer_swapped: bool,
    /// The source type changed and the source was recreated.
    pub source_recreated: bool,
}

/// How long the grid may go without input before the selection is cleared.
const AUTO_DESELECT_AFTER: std::time::Duration = std::time::Duration::from_secs(10);

impl GridLayout {
    /// Create a new grid layout with access to app configuration for global theme
    pub fn new(config: GridConfig, app_config: Rc<RefCell<AppConfig>>) -> Self {
        let overlay = Overlay::new();
        let container = Fixed::new();

        // Create drop zone visualization layer
        let drop_zone_layer = DrawingArea::new();
        drop_zone_layer.set_can_target(false); // Don't capture events

        // Wrap config in Rc<RefCell<>> for shared mutable access
        let config = Rc::new(RefCell::new(config));

        // Set the container size
        let config_borrow = config.borrow();
        let width = config_borrow.columns as i32
            * (config_borrow.cell_width + config_borrow.spacing)
            - config_borrow.spacing;
        let height = config_borrow.rows as i32
            * (config_borrow.cell_height + config_borrow.spacing)
            - config_borrow.spacing;
        drop(config_borrow); // Drop borrow before moving config

        container.set_size_request(width, height);
        drop_zone_layer.set_size_request(width, height);

        // Setup overlay layers
        overlay.set_child(Some(&container));
        overlay.add_overlay(&drop_zone_layer);

        let grid_layout = Self {
            config,
            overlay,
            container,
            drop_zone_layer,
            panels: Rc::new(RefCell::new(Vec::new())),
            panel_states: Rc::new(RefCell::new(HashMap::new())),
            selected_panels: Rc::new(RefCell::new(HashSet::new())),
            occupied_cells: Rc::new(RefCell::new(HashSet::new())),
            drag_preview_cells: Rc::new(RefCell::new(Vec::new())),
            is_dragging: Rc::new(RefCell::new(false)),
            resize_origin: Rc::new(RefCell::new(None)),
            selection_box: Rc::new(RefCell::new(None)),
            on_change: Rc::new(RefCell::new(None)),
            on_borderless_drag: Rc::new(RefCell::new(None)),
            viewport_size: Rc::new(RefCell::new((800, 600))), // Default, updated by main window
            app_config,
            self_weak: None,
        };

        grid_layout.setup_drop_zone_drawing();
        grid_layout.setup_container_interaction();
        grid_layout.setup_auto_deselect();
        grid_layout
    }

    /// Clear the selection once the grid has had no input for
    /// [`AUTO_DESELECT_AFTER`]: a capture-phase controller notes the time of
    /// every pointer, scroll and button event on the grid, and a once-a-second
    /// check (which returns at once while nothing is selected) clears the
    /// selected panels' highlight. A drag in progress keeps the selection.
    fn setup_auto_deselect(&self) {
        use std::time::Instant;
        let last_input = Rc::new(std::cell::Cell::new(Instant::now()));

        let watch = gtk4::EventControllerLegacy::new();
        watch.set_propagation_phase(gtk4::PropagationPhase::Capture);
        {
            let last_input = last_input.clone();
            watch.connect_event(move |_, _| {
                last_input.set(Instant::now());
                gtk4::glib::Propagation::Proceed
            });
        }
        self.container.add_controller(watch);

        let selected_panels = Rc::downgrade(&self.selected_panels);
        let panel_states = Rc::downgrade(&self.panel_states);
        let is_dragging = Rc::downgrade(&self.is_dragging);
        gtk4::glib::timeout_add_seconds_local(1, move || {
            let (Some(selected), Some(states), Some(dragging)) = (
                selected_panels.upgrade(),
                panel_states.upgrade(),
                is_dragging.upgrade(),
            ) else {
                return gtk4::glib::ControlFlow::Break; // the grid is gone
            };
            if selected.borrow().is_empty()
                || *dragging.borrow()
                || last_input.get().elapsed() < AUTO_DESELECT_AFTER
            {
                return gtk4::glib::ControlFlow::Continue;
            }
            // Release the set before touching widgets (gotcha 12).
            let ids: Vec<String> = selected.borrow_mut().drain().collect();
            let states = states.borrow();
            for id in ids {
                if let Some(state) = states.get(&id) {
                    state.frame.remove_css_class("selected");
                }
            }
            gtk4::glib::ControlFlow::Continue
        });
    }

    /// Store the weak self-reference (see the field doc) and publish it for
    /// [`grid_weak`].
    pub fn set_self_weak(&mut self, weak: Weak<RefCell<GridLayout>>) {
        GRID_WEAK.with(|g| *g.borrow_mut() = Some(weak.clone()));
        self.self_weak = Some(weak);
    }

    /// Weak handle to this grid, for dialogs that outlive the action that
    /// opened them.
    pub fn self_weak(&self) -> Option<Weak<RefCell<GridLayout>>> {
        self.self_weak.clone()
    }

    /// The application config shared with the main window.
    pub fn app_config(&self) -> Rc<RefCell<AppConfig>> {
        self.app_config.clone()
    }

    /// Find a panel by id.
    pub fn panel_by_id(&self, id: &str) -> Option<Arc<RwLock<Panel>>> {
        self.panels
            .borrow()
            .iter()
            .find(|p| p.blocking_read().id == id)
            .cloned()
    }

    /// Apply a complete `PanelData` to a live panel: the one place that knows
    /// how to turn an edited configuration into grid state.
    ///
    /// Handles, in order: size change with collision check (on collision only
    /// the size is kept as before), occupied-cell bookkeeping for
    /// `ignore_collision`, writing the resolved theme into a combo frame,
    /// `Panel::update_from_data` (source/displayer recreation, shared-source
    /// re-key, typed config application), the displayer widget swap when the
    /// type changed (context menu re-attached through the same path
    /// `add_panel` uses), corner-radius CSS, size requests, z-order,
    /// indicator background timer, redraws, and the dirty callback.
    ///
    /// Position (`x`, `y`) is owned by drag-and-drop and is always taken from
    /// the live panel, not from `data`.
    pub(crate) fn apply_panel_data(
        &self,
        panel: &Arc<RwLock<Panel>>,
        mut data: PanelData,
    ) -> anyhow::Result<ApplyOutcome> {
        let registry = crate::core::global_registry();
        let mut outcome = ApplyOutcome::default();

        let (panel_id, old_geometry, old_z, old_ignore, old_radius, old_source_type, old_displayer) = {
            let g = panel.blocking_read();
            (
                g.id.clone(),
                g.geometry,
                g.z_index,
                g.ignore_collision,
                g.corner_radius,
                g.source.metadata().id.clone(),
                g.displayer.id().to_string(),
            )
        };
        data.geometry.x = old_geometry.x;
        data.geometry.y = old_geometry.y;
        data.id = panel_id.clone();

        // --- Size + collision + occupied cells --------------------------------
        let new_ignore = data.appearance.ignore_collision;
        let mut size_changed = data.geometry.width != old_geometry.width
            || data.geometry.height != old_geometry.height;
        {
            let mut occupied = self.occupied_cells.borrow_mut();
            if !old_ignore {
                for dx in 0..old_geometry.width {
                    for dy in 0..old_geometry.height {
                        occupied.remove(&(old_geometry.x + dx, old_geometry.y + dy));
                    }
                }
            }
            if size_changed && !new_ignore {
                let g = data.geometry;
                let collides = (0..g.width)
                    .any(|dx| (0..g.height).any(|dy| occupied.contains(&(g.x + dx, g.y + dy))));
                if collides {
                    log::warn!(
                        "Cannot resize panel {}: collision detected; keeping size, applying the rest",
                        panel_id
                    );
                    data.geometry = old_geometry;
                    size_changed = false;
                    outcome.size_reverted = true;
                }
            }
            if !new_ignore {
                let g = data.geometry;
                for dx in 0..g.width {
                    for dy in 0..g.height {
                        occupied.insert((g.x + dx, g.y + dy));
                    }
                }
            }
        }

        // --- Theme: a combo frame carries the resolved theme as a cache ------
        let theme = self
            .app_config
            .borrow()
            .resolve_theme_for(&data.theme, data.group_id.as_deref());
        if let Some(frame_theme) = data.displayer_config.theme_mut() {
            *frame_theme = theme.clone();
        }
        // --- Groups: the source's groups own the structure; the frame caches it
        data.sync_group_structure();

        let new_geometry = data.geometry;
        let new_radius = data.appearance.corner_radius;
        let new_z = data.appearance.z_index;
        let displayer_changed = data.displayer_config.displayer_type() != old_displayer;
        outcome.source_recreated = data.source_config.source_type() != old_source_type;

        // --- Panel: configs, source, displayer --------------------------------
        {
            let mut g = panel.blocking_write();
            g.update_from_data_with_registry(data, registry)?;
            // Standalone displayers take the theme from the `global_theme`
            // key; applying a typed config alone would leave it stale.
            if let Err(e) = g.apply_resolved_theme(&theme) {
                log::warn!("Panel {}: theme push failed: {}", panel_id, e);
            }
        }

        // --- Widgets ------------------------------------------------------------
        let (frame, mut widget, background_area) = {
            let states = self.panel_states.borrow();
            let state = states
                .get(&panel_id)
                .ok_or_else(|| anyhow::anyhow!("no grid state for panel {}", panel_id))?;
            (
                state.frame.clone(),
                state.widget.clone(),
                state.background_area.clone(),
            )
        };
        let cfg = *self.config.borrow();
        let pixel_width = new_geometry.width as i32 * cfg.cell_width
            + (new_geometry.width as i32 - 1) * cfg.spacing;
        let pixel_height = new_geometry.height as i32 * cfg.cell_height
            + (new_geometry.height as i32 - 1) * cfg.spacing;

        if displayer_changed {
            let (new_widget, displayer_id) = {
                let g = panel.blocking_read();
                (g.displayer.create_widget(), g.displayer.id().to_string())
            };
            new_widget.set_size_request(pixel_width, pixel_height);
            new_widget.add_css_class("transparent-background");
            attach_clock_click_handler(&new_widget, panel, &displayer_id);

            // Swap inside the existing overlay (rebuilding it orphaned the old
            // widget tree and segfaulted on the next swap; see git 58b5372).
            if let Some(overlay) = frame.child().and_then(|w| w.downcast::<Overlay>().ok()) {
                overlay.remove_overlay(&widget);
                overlay.add_overlay(&new_widget);
            } else {
                if let Some(old) = background_area
                    .parent()
                    .and_then(|w| w.downcast::<Overlay>().ok())
                {
                    old.set_child(Widget::NONE);
                }
                let overlay = Overlay::new();
                overlay.set_child(Some(&background_area));
                overlay.add_overlay(&new_widget);
                frame.set_child(Some(&overlay));
            }

            // Unparent the old context popover before its DrawingArea goes,
            // then re-attach the menu through the same path add_panel uses.
            let old_popover = {
                let mut states = self.panel_states.borrow_mut();
                states.get_mut(&panel_id).and_then(|state| {
                    state.widget = new_widget.clone();
                    state.context_popover.take()
                })
            };
            if let Some(p) = old_popover {
                p.unparent();
            }
            let popover = self.setup_context_menu(&new_widget, panel.clone(), panel_id.clone());
            if let Some(state) = self.panel_states.borrow_mut().get_mut(&panel_id) {
                state.context_popover = Some(popover);
            }
            widget = new_widget;
            outcome.displayer_swapped = true;
        }

        if (new_radius - old_radius).abs() > 0.01 {
            apply_corner_radius_css(&frame, &panel_id, new_radius);
        }

        if size_changed || displayer_changed {
            widget.set_size_request(pixel_width, pixel_height);
            frame.set_size_request(pixel_width, pixel_height);
            background_area.set_size_request(pixel_width, pixel_height);
            widget.queue_resize();
            frame.queue_resize();
            background_area.queue_resize();
            self.update_content_bounds();
        }

        if new_z != old_z {
            self.reorder_panels_by_z_index();
        }

        ensure_indicator_background_timer(panel, &background_area);

        background_area.queue_draw();
        widget.queue_draw();
        self.drop_zone_layer.queue_draw();

        if let Some(callback) = self.on_change.borrow().as_ref() {
            callback();
        }

        Ok(outcome)
    }

    /// Set a callback to be called when panel positions change
    pub fn set_on_change<F>(&mut self, callback: F)
    where
        F: Fn() + 'static,
    {
        *self.on_change.borrow_mut() = Some(Box::new(callback));
    }

    /// Set a callback for borderless window drag (move/resize)
    /// The callback receives the gesture and coordinates, and returns true if it handled the event
    pub fn set_on_borderless_drag<F>(&mut self, callback: F)
    where
        F: Fn(&gtk4::GestureDrag, f64, f64) -> bool + 'static,
    {
        *self.on_borderless_drag.borrow_mut() = Some(Box::new(callback));
    }

    /// Get the list of panels (clones the Vec of Arcs)
    pub fn get_panels(&self) -> Vec<Arc<RwLock<Panel>>> {
        self.panels.borrow().clone()
    }

    /// Access panels without cloning the Vec
    ///
    /// Use this when you need to iterate over panels but don't need to store the list.
    /// The closure receives a slice reference, avoiding the Vec clone.
    #[inline]
    pub fn with_panels<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&[Arc<RwLock<Panel>>]) -> R,
    {
        f(&self.panels.borrow())
    }

    /// Get the number of panels without cloning
    #[inline]
    pub fn panels_len(&self) -> usize {
        self.panels.borrow().len()
    }

    /// Find an available position for a panel with the given dimensions
    /// Returns (x, y) grid coordinates where the panel can be placed
    pub fn find_available_position(&self, width: u32, height: u32) -> (u32, u32) {
        let occupied = self.occupied_cells.borrow();
        let config = self.config.borrow();

        // Search within actual grid dimensions (with some overflow for expansion)
        // Add panel size to allow placing at edges, cap at reasonable max
        let max_x = (config.columns + width).min(100);
        let max_y = (config.rows + height).min(100);

        // Search for available position starting from (0, 0)
        // Scan row by row, column by column
        for y in 0..max_y {
            'next_x: for x in 0..max_x {
                // Check if all cells for this panel would be available
                for dx in 0..width {
                    for dy in 0..height {
                        if occupied.contains(&(x + dx, y + dy)) {
                            continue 'next_x;
                        }
                    }
                }
                // All cells are available
                return (x, y);
            }
        }

        // Fallback: return (0, 0) if no space found
        (0, 0)
    }

    /// Check if placing a panel at the given position would collide with existing panels
    /// Returns true if there would be a collision
    pub fn check_collision(&self, x: u32, y: u32, width: u32, height: u32) -> bool {
        let occupied = self.occupied_cells.borrow();

        for dx in 0..width {
            for dy in 0..height {
                if occupied.contains(&(x + dx, y + dy)) {
                    return true;
                }
            }
        }

        false
    }

    /// Check if a pixel coordinate (relative to the grid container) is on any panel.
    /// Used to determine if a right-click should show the panel menu or the window menu.
    pub fn is_point_on_panel(&self, x: f64, y: f64) -> bool {
        let config = self.config.borrow();
        let states = self.panel_states.borrow();

        for state in states.values() {
            // One-time user action (right-click dispatch): use blocking_read so a
            // contended lock can't make the right-click open the wrong menu.
            let geom = {
                let panel_guard = state.panel.blocking_read();
                panel_guard.geometry
            };
            let panel_x = geom.x as f64 * (config.cell_width + config.spacing) as f64;
            let panel_y = geom.y as f64 * (config.cell_height + config.spacing) as f64;
            let panel_w = geom.width as f64 * config.cell_width as f64
                + (geom.width as f64 - 1.0) * config.spacing as f64;
            let panel_h = geom.height as f64 * config.cell_height as f64
                + (geom.height as f64 - 1.0) * config.spacing as f64;

            if x >= panel_x && x < panel_x + panel_w && y >= panel_y && y < panel_y + panel_h {
                return true;
            }
        }

        false
    }

    /// Setup drop zone visualization
    fn setup_drop_zone_drawing(&self) {
        let config = self.config.clone();
        let occupied_cells = self.occupied_cells.clone();
        let drag_preview_cells = self.drag_preview_cells.clone();
        let is_dragging = self.is_dragging.clone();
        let resize_origin = self.resize_origin.clone();
        let selection_box = self.selection_box.clone();
        let viewport_size = self.viewport_size.clone();

        self.drop_zone_layer
            .set_draw_func(move |_, cr, width, height| {
                // Paint transparent fill so GL renderer has valid texture content.
                // Without this, the draw_func may return without any Cairo operations
                // when there's no selection and no drag, leaving the GL texture
                // uninitialized on some drivers.
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.0);
                cr.paint().ok();

                let config = config.borrow();
                let sel_box = selection_box.borrow();
                let viewport = *viewport_size.borrow();

                // Draw selection box if present
                if let Some((x1, y1, x2, y2)) = *sel_box {
                    let rect_x = x1.min(x2);
                    let rect_y = y1.min(y2);
                    let rect_width = (x2 - x1).abs();
                    let rect_height = (y2 - y1).abs();

                    // Fill
                    cr.set_source_rgba(0.2, 0.5, 0.8, 0.2);
                    cr.rectangle(rect_x, rect_y, rect_width, rect_height);
                    cr.fill().ok();

                    // Border
                    cr.set_source_rgba(0.2, 0.5, 0.8, 0.8);
                    cr.set_line_width(2.0);
                    cr.rectangle(rect_x, rect_y, rect_width, rect_height);
                    cr.stroke().ok();
                }
                drop(sel_box);

                // Only draw grid when actively dragging panels
                if !*is_dragging.borrow() {
                    return;
                }

                let occupied = occupied_cells.borrow();
                let preview_panels = drag_preview_cells.borrow();
                let own_cells = *resize_origin.borrow();

                // Calculate available columns and rows based on actual widget size
                let available_cols =
                    (width as f64 / (config.cell_width + config.spacing) as f64).floor() as u32;
                let available_rows =
                    (height as f64 / (config.cell_height + config.spacing) as f64).floor() as u32;

                // Draw grid lines
                cr.set_source_rgba(0.3, 0.3, 0.3, 0.3);
                cr.set_line_width(1.0);

                for col in 0..=available_cols {
                    let x = col as f64 * (config.cell_width + config.spacing) as f64;
                    cr.move_to(x, 0.0);
                    cr.line_to(x, height as f64);
                }

                for row in 0..=available_rows {
                    let y = row as f64 * (config.cell_height + config.spacing) as f64;
                    cr.move_to(0.0, y);
                    cr.line_to(width as f64, y);
                }
                cr.stroke().ok();

                // Draw viewport boundary rectangles (window-sized areas)
                // Only draw if viewport is valid (non-zero dimensions)
                if viewport.0 > 0 && viewport.1 > 0 {
                    let vp_width = viewport.0 as f64;
                    let vp_height = viewport.1 as f64;

                    // Calculate how many viewports fit in the grid area
                    let vp_cols = (width as f64 / vp_width).ceil() as i32;
                    let vp_rows = (height as f64 / vp_height).ceil() as i32;

                    // Draw viewport boundary rectangles with dashed lines
                    cr.save().ok();
                    cr.set_source_rgba(0.9, 0.6, 0.1, 0.7); // Orange color for visibility
                    cr.set_line_width(2.0);
                    cr.set_dash(&[8.0, 4.0], 0.0);

                    for vp_row in 0..vp_rows {
                        for vp_col in 0..vp_cols {
                            let rect_x = vp_col as f64 * vp_width;
                            let rect_y = vp_row as f64 * vp_height;

                            // Only draw if within grid bounds
                            if rect_x < width as f64 && rect_y < height as f64 {
                                cr.rectangle(rect_x, rect_y, vp_width, vp_height);
                            }
                        }
                    }
                    cr.stroke().ok();

                    // Add viewport labels at top-left of each viewport
                    // OPTIMIZATION: Reuse string buffer to avoid allocations in render loop
                    cr.set_source_rgba(0.9, 0.6, 0.1, 0.9);
                    let mut label_buf = String::with_capacity(16);
                    for vp_row in 0..vp_rows {
                        for vp_col in 0..vp_cols {
                            let rect_x = vp_col as f64 * vp_width + 5.0;
                            let rect_y = vp_row as f64 * vp_height + 15.0;

                            if rect_x < width as f64 && rect_y < height as f64 {
                                label_buf.clear();
                                use std::fmt::Write;
                                let _ = write!(label_buf, "Page {}", vp_row * vp_cols + vp_col + 1);
                                cr.move_to(rect_x, rect_y);
                                pango_show_text(
                                    cr,
                                    &label_buf,
                                    "Sans",
                                    gtk4::cairo::FontSlant::Normal,
                                    gtk4::cairo::FontWeight::Normal,
                                    12.0,
                                );
                            }
                        }
                    }
                    cr.restore().ok();
                }

                // Highlight occupied cells in red
                for (cell_x, cell_y) in occupied.iter() {
                    let x = *cell_x as f64 * (config.cell_width + config.spacing) as f64;
                    let y = *cell_y as f64 * (config.cell_height + config.spacing) as f64;

                    cr.set_source_rgba(1.0, 0.0, 0.0, 0.2);
                    cr.rectangle(x, y, config.cell_width as f64, config.cell_height as f64);
                    cr.fill().ok();
                }

                // Highlight drop preview for all selected panels
                for (preview_x, preview_y, panel_width, panel_height) in preview_panels.iter() {
                    let x = *preview_x as f64 * (config.cell_width + config.spacing) as f64;
                    let y = *preview_y as f64 * (config.cell_height + config.spacing) as f64;
                    let rect_width = *panel_width as f64 * config.cell_width as f64
                        + (*panel_width as f64 - 1.0) * config.spacing as f64;
                    let rect_height = *panel_height as f64 * config.cell_height as f64
                        + (*panel_height as f64 - 1.0) * config.spacing as f64;

                    // Check if any cell in this panel would collide
                    let mut has_collision = false;
                    for dx in 0..*panel_width {
                        for dy in 0..*panel_height {
                            let cell = (preview_x + dx, preview_y + dy);
                            let own = own_cells
                                .as_ref()
                                .is_some_and(|g| grid_resize::contains(g, cell));
                            if !own && occupied.contains(&cell) {
                                has_collision = true;
                                break;
                            }
                        }
                        if has_collision {
                            break;
                        }
                    }

                    // Green if valid, red if collision
                    if has_collision {
                        cr.set_source_rgba(1.0, 0.0, 0.0, 0.4);
                    } else {
                        cr.set_source_rgba(0.0, 1.0, 0.0, 0.4);
                    }

                    cr.rectangle(x, y, rect_width, rect_height);
                    cr.fill().ok();

                    // Border
                    cr.set_source_rgba(1.0, 1.0, 1.0, 0.8);
                    cr.set_line_width(2.0);
                    cr.rectangle(x, y, rect_width, rect_height);
                    cr.stroke().ok();
                }
            });
    }

    /// Give a panel new cells (position and size) without touching anything
    /// else about it: what a drag of its edges ends in. Returns `false`, with
    /// nothing changed, when the new cells would overlap another panel.
    pub fn set_panel_geometry(&self, panel_id: &str, new: PanelGeometry) -> bool {
        let Some((panel, frame, widget, background_area)) =
            self.panel_states.borrow().get(panel_id).map(|state| {
                (
                    state.panel.clone(),
                    state.frame.clone(),
                    state.widget.clone(),
                    state.background_area.clone(),
                )
            })
        else {
            return false;
        };
        let new = PanelGeometry {
            width: new.width.max(1),
            height: new.height.max(1),
            ..new
        };
        // One-time user action: wait for the lock rather than skip.
        let (old, ignore_collision) = {
            let g = panel.blocking_read();
            (g.geometry, g.ignore_collision)
        };
        if (old.x, old.y, old.width, old.height) == (new.x, new.y, new.width, new.height) {
            return true;
        }

        if !ignore_collision {
            let mut occupied = self.occupied_cells.borrow_mut();
            if grid_resize::collides(&occupied, &old, &new) {
                return false;
            }
            for dx in 0..old.width {
                for dy in 0..old.height {
                    occupied.remove(&(old.x + dx, old.y + dy));
                }
            }
            for dx in 0..new.width {
                for dy in 0..new.height {
                    occupied.insert((new.x + dx, new.y + dy));
                }
            }
        }

        panel.blocking_write().geometry = new;

        let cfg = *self.config.borrow();
        let pixel_x = new.x as i32 * (cfg.cell_width + cfg.spacing);
        let pixel_y = new.y as i32 * (cfg.cell_height + cfg.spacing);
        let pixel_width = new.width as i32 * cfg.cell_width + (new.width as i32 - 1) * cfg.spacing;
        let pixel_height =
            new.height as i32 * cfg.cell_height + (new.height as i32 - 1) * cfg.spacing;

        self.container.move_(&frame, pixel_x as f64, pixel_y as f64);
        widget.set_size_request(pixel_width, pixel_height);
        frame.set_size_request(pixel_width, pixel_height);
        background_area.set_size_request(pixel_width, pixel_height);
        widget.queue_resize();
        frame.queue_resize();
        background_area.queue_resize();
        self.update_content_bounds();

        background_area.queue_draw();
        widget.queue_draw();
        self.drop_zone_layer.queue_draw();

        if let Some(callback) = self.on_change.borrow().as_ref() {
            callback();
        }
        true
    }

    /// Resize a selected panel by dragging its edges or corners.
    ///
    /// One capture-phase gesture on the container serves every panel: it sees
    /// a press before the panel's own click and move gestures and claims it
    /// only when it lands on the edge band of a selected panel, so panels
    /// need no wiring of their own (their widgets are built in three places).
    /// The drag shows the drop preview; the size is applied on release.
    fn setup_resize_interaction(&self) {
        struct ResizeDrag {
            id: String,
            edges: Edges,
            orig: PanelGeometry,
        }

        // The edge band of a selected panel under the point, the topmost
        // panel's when several are there.
        let handle_at = {
            let panel_states = self.panel_states.clone();
            let selected_panels = self.selected_panels.clone();
            let container = self.container.clone();
            move |x: f64, y: f64| -> Option<(String, Edges)> {
                let selected = selected_panels.try_borrow().ok()?;
                if selected.is_empty() {
                    return None;
                }
                let states = panel_states.try_borrow().ok()?;
                selected
                    .iter()
                    .filter_map(|id| {
                        let state = states.get(id)?;
                        let (px, py) = container.child_position(&state.frame);
                        let rect = (
                            px,
                            py,
                            state.frame.width() as f64,
                            state.frame.height() as f64,
                        );
                        let edges = grid_resize::hit_edges(x, y, rect)?;
                        let z = state.panel.try_read().map(|g| g.z_index).unwrap_or(0);
                        Some((z, id.clone(), edges))
                    })
                    .max_by_key(|(z, _, _)| *z)
                    .map(|(_, id, edges)| (id, edges))
            }
        };
        let handle_at = Rc::new(handle_at);
        let active: Rc<RefCell<Option<ResizeDrag>>> = Rc::new(RefCell::new(None));

        // --- Cursor: show what a drag from here would do -----------------------
        let motion = gtk4::EventControllerMotion::new();
        motion.set_propagation_phase(gtk4::PropagationPhase::Capture);
        {
            let handle_at = handle_at.clone();
            let active = active.clone();
            let container = self.container.clone();
            // set_cursor_from_name is only called when the cursor changes
            let shown: Rc<RefCell<Option<&'static str>>> = Rc::new(RefCell::new(None));
            let shown_leave = shown.clone();
            let container_leave = container.clone();
            motion.connect_motion(move |controller, x, y| {
                if active.borrow().is_some() {
                    return; // keep the drag's cursor
                }
                let ctrl = controller
                    .current_event_state()
                    .contains(ModifierType::CONTROL_MASK);
                let cursor = if ctrl {
                    None
                } else {
                    handle_at(x, y).map(|(_, edges)| edges.cursor())
                };
                if *shown.borrow() != cursor {
                    *shown.borrow_mut() = cursor;
                    container.set_cursor_from_name(cursor);
                }
            });
            motion.connect_leave(move |_| {
                if shown_leave.borrow_mut().take().is_some() {
                    container_leave.set_cursor_from_name(None);
                }
            });
        }
        self.container.add_controller(motion);

        // --- The drag ------------------------------------------------------------
        let drag = GestureDrag::new();
        drag.set_button(1);
        drag.set_propagation_phase(gtk4::PropagationPhase::Capture);

        let pitch = {
            let config = self.config.clone();
            move || {
                let c = config.borrow();
                (
                    (c.cell_width + c.spacing) as f64,
                    (c.cell_height + c.spacing) as f64,
                )
            }
        };

        {
            let active = active.clone();
            let panel_states = self.panel_states.clone();
            let is_dragging = self.is_dragging.clone();
            let resize_origin = self.resize_origin.clone();
            let preview = self.drag_preview_cells.clone();
            let drop_zone = self.drop_zone_layer.clone();
            drag.connect_drag_begin(move |gesture, x, y| {
                *active.borrow_mut() = None;
                // Ctrl+click toggles the selection and Ctrl+drag copies
                // (or moves a borderless window); leave those alone.
                if gesture
                    .current_event_state()
                    .contains(ModifierType::CONTROL_MASK)
                {
                    return;
                }
                let Some((id, edges)) = handle_at(x, y) else {
                    return;
                };
                let Some(panel) = panel_states.borrow().get(&id).map(|s| s.panel.clone()) else {
                    return;
                };
                let (orig, ignore_collision) = {
                    let g = panel.blocking_read();
                    (g.geometry, g.ignore_collision)
                };
                // From here the press is ours: the panel's click and move
                // gestures and the box selection never see it.
                gesture.set_state(gtk4::EventSequenceState::Claimed);

                *resize_origin.borrow_mut() = (!ignore_collision).then_some(orig);
                *preview.borrow_mut() = vec![(orig.x, orig.y, orig.width, orig.height)];
                *is_dragging.borrow_mut() = true;
                *active.borrow_mut() = Some(ResizeDrag { id, edges, orig });
                drop_zone.queue_draw();
            });
        }

        {
            let active = active.clone();
            let preview = self.drag_preview_cells.clone();
            let drop_zone = self.drop_zone_layer.clone();
            let pitch = pitch.clone();
            drag.connect_drag_update(move |_, offset_x, offset_y| {
                let active = active.borrow();
                let Some(drag) = active.as_ref() else {
                    return;
                };
                let g = grid_resize::resized(drag.orig, drag.edges, (offset_x, offset_y), pitch());
                let rects = vec![(g.x, g.y, g.width, g.height)];
                let mut preview = preview.borrow_mut();
                if *preview != rects {
                    *preview = rects;
                    drop(preview);
                    drop_zone.queue_draw();
                }
            });
        }

        // Ends the drag's display whether it was released or cancelled.
        let finish = {
            let active = active.clone();
            let is_dragging = self.is_dragging.clone();
            let resize_origin = self.resize_origin.clone();
            let preview = self.drag_preview_cells.clone();
            let drop_zone = self.drop_zone_layer.clone();
            move || -> Option<ResizeDrag> {
                let drag = active.borrow_mut().take()?;
                *is_dragging.borrow_mut() = false;
                *resize_origin.borrow_mut() = None;
                preview.borrow_mut().clear();
                drop_zone.queue_draw();
                Some(drag)
            }
        };

        {
            let finish = finish.clone();
            drag.connect_drag_end(move |_, offset_x, offset_y| {
                let Some(drag) = finish() else {
                    return;
                };
                let new = grid_resize::resized(drag.orig, drag.edges, (offset_x, offset_y), pitch());
                // The grid is reached the way the dialogs reach it; a new
                // size that overlaps another panel is simply not taken (the
                // preview was red).
                let Some(grid) = grid_weak().and_then(|weak| weak.upgrade()) else {
                    log::warn!("Resize of panel {} dropped: no grid", drag.id);
                    return;
                };
                // Bound first: the `Ref` must not outlive `grid`.
                let borrowed = grid.try_borrow();
                match borrowed {
                    Ok(grid) => {
                        if !grid.set_panel_geometry(&drag.id, new) {
                            log::info!("Resize of panel {} not applied: overlap", drag.id);
                        }
                    }
                    Err(_) => log::warn!("Resize of panel {} dropped: grid busy", drag.id),
                }
            });
        }
        drag.connect_cancel(move |_, _| {
            finish();
        });

        self.container.add_controller(drag);
    }

    /// Setup container interaction for box selection and deselection
    fn setup_container_interaction(&self) {
        self.setup_resize_interaction();

        // Click on empty space to deselect all
        let click_gesture = GestureClick::new();
        click_gesture.set_button(1);

        let panel_states = self.panel_states.clone();
        let selected_panels = self.selected_panels.clone();

        click_gesture.connect_pressed(move |_, _, x, y| {
            // Check if click is on empty space (not on any panel)
            let states = panel_states.borrow();
            let mut clicked_on_panel = false;

            for state in states.values() {
                if let Some(parent) = state.frame.parent() {
                    if let Ok(fixed) = parent.downcast::<Fixed>() {
                        let (panel_x, panel_y) = fixed.child_position(&state.frame);
                        let panel_width = state.frame.width() as f64;
                        let panel_height = state.frame.height() as f64;

                        if x >= panel_x
                            && x <= panel_x + panel_width
                            && y >= panel_y
                            && y <= panel_y + panel_height
                        {
                            clicked_on_panel = true;
                            break;
                        }
                    }
                }
            }

            // If click is on empty space, deselect all
            if !clicked_on_panel {
                let mut selected = selected_panels.borrow_mut();
                for (id, state) in states.iter() {
                    if selected.contains(id) {
                        state.frame.remove_css_class("selected");
                    }
                }
                selected.clear();
            }
        });

        self.container.add_controller(click_gesture);

        // Global right-click handler - dispatches to panel context menus based on position
        let right_click_gesture = GestureClick::new();
        right_click_gesture.set_button(3); // Right mouse button
        let panel_states_right = self.panel_states.clone();

        right_click_gesture.connect_pressed(move |gesture, _, x, y| {
            // Find all panels at this position and pick the topmost one (highest z_index)
            let states = panel_states_right.borrow();

            // Collect all panels that contain the click point, along with their z_index
            let mut candidates: Vec<(&PanelState, i32, f64, f64, f64, f64)> = Vec::new();

            for (_panel_id, state) in states.iter() {
                if let Some(parent) = state.frame.parent() {
                    if let Ok(fixed) = parent.downcast::<Fixed>() {
                        let (panel_x, panel_y) = fixed.child_position(&state.frame);
                        let panel_width = state.frame.width() as f64;
                        let panel_height = state.frame.height() as f64;

                        if x >= panel_x
                            && x <= panel_x + panel_width
                            && y >= panel_y
                            && y <= panel_y + panel_height
                        {
                            // Get z_index from the panel using try_read with fallback
                            let z_index = state.panel.try_read().map(|g| g.z_index).unwrap_or(0);
                            candidates.push((
                                state,
                                z_index,
                                panel_x,
                                panel_y,
                                panel_width,
                                panel_height,
                            ));
                        }
                    }
                }
            }

            // Sort by z_index descending (highest z_index = topmost panel)
            candidates.sort_by_key(|c| std::cmp::Reverse(c.1));

            // Show context menu for the topmost panel
            if let Some((state, _, panel_x, panel_y, panel_width, panel_height)) =
                candidates.first()
            {
                if let Some(ref popover) = state.context_popover {
                    let local_x = x - panel_x;
                    let local_y = y - panel_y;

                    // Clamp to panel bounds to ensure popover appears within panel
                    let clamped_x = local_x.max(10.0).min(*panel_width - 10.0);
                    let clamped_y = local_y.max(10.0).min(*panel_height - 10.0);
                    popover.set_pointing_to(Some(&gtk4::gdk::Rectangle::new(
                        clamped_x as i32,
                        clamped_y as i32,
                        1,
                        1,
                    )));
                    popover.popup();
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                }
            }
        });

        self.container.add_controller(right_click_gesture);

        // Drag from empty space for box selection
        let drag_gesture = GestureDrag::new();
        drag_gesture.set_button(1);

        let selection_box = self.selection_box.clone();
        let drop_zone_layer = self.drop_zone_layer.clone();
        let panel_states_drag = self.panel_states.clone();
        let selected_panels_drag = self.selected_panels.clone();

        // Store whether drag started on empty space
        let drag_on_empty_space: Rc<RefCell<bool>> = Rc::new(RefCell::new(false));
        let drag_start_pos: Rc<RefCell<Option<(f64, f64)>>> = Rc::new(RefCell::new(None));
        // Track if borderless drag callback claimed the gesture
        let borderless_drag_claimed: Rc<RefCell<bool>> = Rc::new(RefCell::new(false));

        let drag_on_empty_space_begin = drag_on_empty_space.clone();
        let drag_start_pos_begin = drag_start_pos.clone();
        let panel_states_begin = panel_states_drag.clone();
        let borderless_drag_callback = self.on_borderless_drag.clone();
        let borderless_drag_claimed_begin = borderless_drag_claimed.clone();

        drag_gesture.connect_drag_begin(move |gesture, x, y| {
            // Reset claimed state
            *borderless_drag_claimed_begin.borrow_mut() = false;

            // First, check if borderless drag callback wants to handle this
            if let Some(ref callback) = *borderless_drag_callback.borrow() {
                if callback(gesture, x, y) {
                    // Callback handled it (e.g., started window move/resize)
                    *borderless_drag_claimed_begin.borrow_mut() = true;
                    return;
                }
            }

            // Check if drag started on empty space
            let states = panel_states_begin.borrow();
            let mut on_panel = false;

            for state in states.values() {
                if let Some(parent) = state.frame.parent() {
                    if let Ok(fixed) = parent.downcast::<Fixed>() {
                        let (panel_x, panel_y) = fixed.child_position(&state.frame);
                        let panel_width = state.frame.width() as f64;
                        let panel_height = state.frame.height() as f64;

                        if x >= panel_x
                            && x <= panel_x + panel_width
                            && y >= panel_y
                            && y <= panel_y + panel_height
                        {
                            on_panel = true;
                            break;
                        }
                    }
                }
            }

            *drag_on_empty_space_begin.borrow_mut() = !on_panel;
            if !on_panel {
                *drag_start_pos_begin.borrow_mut() = Some((x, y));
            }
        });

        let drag_on_empty_space_update = drag_on_empty_space.clone();
        let drag_start_pos_update = drag_start_pos.clone();
        let selection_box_update = selection_box.clone();
        let drop_zone_update = drop_zone_layer.clone();
        let borderless_drag_claimed_update = borderless_drag_claimed.clone();

        drag_gesture.connect_drag_update(move |_, offset_x, offset_y| {
            // Skip if borderless callback claimed the gesture
            if *borderless_drag_claimed_update.borrow() {
                return;
            }
            if *drag_on_empty_space_update.borrow() {
                if let Some((start_x, start_y)) = *drag_start_pos_update.borrow() {
                    let end_x = start_x + offset_x;
                    let end_y = start_y + offset_y;

                    *selection_box_update.borrow_mut() = Some((start_x, start_y, end_x, end_y));
                    drop_zone_update.queue_draw();
                }
            }
        });

        let drag_on_empty_space_end = drag_on_empty_space.clone();
        let drag_start_pos_end = drag_start_pos.clone();
        let borderless_drag_claimed_end = borderless_drag_claimed.clone();

        drag_gesture.connect_drag_end(move |_, offset_x, offset_y| {
            // Skip if borderless callback claimed the gesture
            if *borderless_drag_claimed_end.borrow() {
                return;
            }
            if *drag_on_empty_space_end.borrow() {
                if let Some((start_x, start_y)) = *drag_start_pos_end.borrow() {
                    let end_x = start_x + offset_x;
                    let end_y = start_y + offset_y;

                    // Check if this was essentially a click (very small drag)
                    let drag_distance = (offset_x * offset_x + offset_y * offset_y).sqrt();
                    let is_click = drag_distance < 5.0;

                    if is_click {
                        // This was a click on empty space - deselect all panels
                        let states = panel_states_drag.borrow();
                        let mut selected = selected_panels_drag.borrow_mut();
                        for (id, state) in states.iter() {
                            if selected.contains(id) {
                                state.frame.remove_css_class("selected");
                            }
                        }
                        selected.clear();
                    } else {
                        // Calculate selection rectangle
                        let rect_x1 = start_x.min(end_x);
                        let rect_y1 = start_y.min(end_y);
                        let rect_x2 = start_x.max(end_x);
                        let rect_y2 = start_y.max(end_y);

                        // Find panels that intersect with selection box
                        let mut states = panel_states_drag.borrow_mut();
                        let mut selected = selected_panels_drag.borrow_mut();

                        for (id, state) in states.iter_mut() {
                            if let Some(parent) = state.frame.parent() {
                                if let Ok(fixed) = parent.downcast::<Fixed>() {
                                    let (panel_x, panel_y) = fixed.child_position(&state.frame);
                                    let panel_width = state.frame.width() as f64;
                                    let panel_height = state.frame.height() as f64;
                                    let panel_x2 = panel_x + panel_width;
                                    let panel_y2 = panel_y + panel_height;

                                    // Check if rectangles intersect
                                    let intersects = !(rect_x2 < panel_x
                                        || rect_x1 > panel_x2
                                        || rect_y2 < panel_y
                                        || rect_y1 > panel_y2);

                                    if intersects && !selected.contains(id) {
                                        selected.insert(id.clone());
                                        state.selected = true;
                                        state.frame.add_css_class("selected");
                                    }
                                }
                            }
                        }
                    }
                }

                // Clear selection box
                *selection_box.borrow_mut() = None;
                *drag_start_pos_end.borrow_mut() = None;
                drop_zone_layer.queue_draw();
            }

            *drag_on_empty_space_end.borrow_mut() = false;
        });

        self.container.add_controller(drag_gesture);

        // Keyboard handling for Delete key
        let key_controller = gtk4::EventControllerKey::new();
        let selected_panels_key = self.selected_panels.clone();
        let panel_states_key = self.panel_states.clone();
        let occupied_cells_key = self.occupied_cells.clone();
        let container_key = self.container.clone();
        let panels_key = self.panels.clone();
        let on_change_key = self.on_change.clone();

        key_controller.connect_key_pressed(move |_, keyval, _keycode, _state| {
            use gtk4::gdk::Key;

            if keyval == Key::Delete || keyval == Key::BackSpace {
                let selected = selected_panels_key.borrow();
                if selected.is_empty() {
                    return gtk4::glib::Propagation::Proceed;
                }

                let selected_ids: Vec<String> = selected.iter().cloned().collect();
                let count = selected_ids.len();
                drop(selected);

                log::info!("Delete key pressed, deleting {} selected panels", count);

                // Show confirmation dialog
                let dialog = gtk4::AlertDialog::builder()
                    .modal(true)
                    .message(format!(
                        "Delete {} Panel{}?",
                        count,
                        if count > 1 { "s" } else { "" }
                    ))
                    .detail(format!(
                        "This will permanently delete the selected panel{}.",
                        if count > 1 { "s" } else { "" }
                    ))
                    .buttons(vec!["Cancel", "Delete"])
                    .default_button(0)
                    .cancel_button(0)
                    .build();

                let selected_panels_del = selected_panels_key.clone();
                let panel_states_del = panel_states_key.clone();
                let occupied_cells_del = occupied_cells_key.clone();
                let container_del = container_key.clone();
                let panels_del = panels_key.clone();
                let on_change_del = on_change_key.clone();

                dialog.choose(
                    None::<&gtk4::Window>,
                    None::<&gtk4::gio::Cancellable>,
                    move |result| {
                        if let Ok(response) = result {
                            if response == 1 {
                                // Delete button clicked
                                delete_selected_panels(
                                    &selected_ids,
                                    &selected_panels_del,
                                    &panel_states_del,
                                    &occupied_cells_del,
                                    &container_del,
                                    &panels_del,
                                    &on_change_del,
                                );
                            }
                        }
                    },
                );

                return gtk4::glib::Propagation::Stop;
            }

            gtk4::glib::Propagation::Proceed
        });

        // Make the overlay focusable to receive key events
        self.overlay.set_focusable(true);
        self.overlay.set_can_focus(true);
        self.overlay.add_controller(key_controller);
    }

    /// Add a panel to the grid
    pub fn add_panel(&mut self, panel: Arc<RwLock<Panel>>) {
        let panel_id = {
            let panel_guard = panel.blocking_read();
            panel_guard.id.clone()
        };

        let geometry = {
            let panel_guard = panel.blocking_read();
            panel_guard.geometry
        };

        // A panel entering the grid renders with its resolved theme
        // (panel → group → global). Without this push a new combo keeps the
        // displayer's default frame theme until the next edit or restart.
        {
            let mut panel_guard = panel.blocking_write();
            let theme = self
                .app_config
                .borrow()
                .resolve_theme_for(&panel_guard.theme_ref(), panel_guard.group_id());
            if let Err(e) = panel_guard.apply_resolved_theme(&theme) {
                log::warn!("Panel {}: theme push failed: {}", panel_id, e);
            }
        }

        // Calculate pixel position
        let config = self.config.borrow();
        let x = geometry.x as i32 * (config.cell_width + config.spacing);
        let y = geometry.y as i32 * (config.cell_height + config.spacing);
        let width = geometry.width as i32 * config.cell_width
            + (geometry.width as i32 - 1) * config.spacing;
        let height = geometry.height as i32 * config.cell_height
            + (geometry.height as i32 - 1) * config.spacing;
        drop(config);

        // Create displayer widget
        let (widget, displayer_id) = {
            let panel_guard = panel.blocking_read();
            (
                panel_guard.displayer.create_widget(),
                panel_guard.displayer.id().to_string(),
            )
        };
        widget.set_size_request(width, height);

        // For clock displayers, add click handler for alarm/timer management
        attach_clock_click_handler(&widget, &panel, &displayer_id);

        // Create background drawing area
        let background_area = DrawingArea::new();
        background_area.set_size_request(width, height);

        // Setup background rendering
        let panel_clone_bg = panel.clone();
        let app_config_bg = self.app_config.clone();
        let background_area_weak = background_area.downgrade();
        background_area.set_draw_func(move |_, cr, w, h| {
            match panel_clone_bg.try_read() {
                Ok(panel_guard) => {
                    let width = w as f64;
                    let height = h as f64;
                    let radius = panel_guard.corner_radius.min(width / 2.0).min(height / 2.0);

                    // Create rounded rectangle path
                    cr.new_path();
                    if radius > 0.0 {
                        cr.arc(
                            radius,
                            radius,
                            radius,
                            std::f64::consts::PI,
                            3.0 * std::f64::consts::PI / 2.0,
                        );
                        cr.arc(
                            width - radius,
                            radius,
                            radius,
                            3.0 * std::f64::consts::PI / 2.0,
                            0.0,
                        );
                        cr.arc(
                            width - radius,
                            height - radius,
                            radius,
                            0.0,
                            std::f64::consts::PI / 2.0,
                        );
                        cr.arc(
                            radius,
                            height - radius,
                            radius,
                            std::f64::consts::PI / 2.0,
                            std::f64::consts::PI,
                        );
                        cr.close_path();
                    } else {
                        cr.rectangle(0.0, 0.0, width, height);
                    }

                    // Render background with clipping
                    cr.save().ok();
                    cr.clip();
                    // Get source values for indicator backgrounds and theme for color resolution
                    let source_values = panel_guard.source.get_values();
                    let theme = app_config_bg
                        .borrow()
                        .resolve_theme_for(&panel_guard.theme_ref(), panel_guard.group_id());
                    if let Err(e) = crate::ui::render_background_with_source_and_theme(
                        cr,
                        &panel_guard.background,
                        width,
                        height,
                        &source_values,
                        Some(&theme),
                    ) {
                        log::warn!("Failed to render background: {}", e);
                    }
                    cr.restore().ok();

                    // Render border if enabled
                    if panel_guard.border.enabled {
                        if radius > 0.0 {
                            cr.arc(
                                radius,
                                radius,
                                radius,
                                std::f64::consts::PI,
                                3.0 * std::f64::consts::PI / 2.0,
                            );
                            cr.arc(
                                width - radius,
                                radius,
                                radius,
                                3.0 * std::f64::consts::PI / 2.0,
                                0.0,
                            );
                            cr.arc(
                                width - radius,
                                height - radius,
                                radius,
                                0.0,
                                std::f64::consts::PI / 2.0,
                            );
                            cr.arc(
                                radius,
                                height - radius,
                                radius,
                                std::f64::consts::PI / 2.0,
                                std::f64::consts::PI,
                            );
                            cr.close_path();
                        } else {
                            cr.rectangle(0.0, 0.0, width, height);
                        }
                        panel_guard.border.color.apply_to_cairo(cr);
                        cr.set_line_width(panel_guard.border.width);
                        cr.stroke().ok();
                    }
                }
                Err(_) => {
                    // Lock contention - draw a fallback solid background and schedule a retry
                    // This ensures the panel is never completely invisible
                    static LOCK_FAIL_COUNT: std::sync::atomic::AtomicU64 =
                        std::sync::atomic::AtomicU64::new(0);
                    let fail_count =
                        LOCK_FAIL_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if fail_count < 10 {
                        log::warn!(
                            "Lock contention during background render (occurrence #{}), drawing fallback",
                            fail_count + 1
                        );
                    } else if fail_count.is_multiple_of(100) {
                        log::warn!(
                            "Persistent lock contention during background render ({} total)",
                            fail_count + 1
                        );
                    }
                    let width = w as f64;
                    let height = h as f64;
                    cr.save().ok();
                    cr.set_source_rgba(0.1, 0.1, 0.1, 0.8); // Dark fallback background
                    cr.rectangle(0.0, 0.0, width, height);
                    cr.fill().ok();
                    cr.restore().ok();

                    if let Some(bg_area) = background_area_weak.upgrade() {
                        gtk4::glib::idle_add_local_once(move || {
                            bg_area.queue_draw();
                        });
                    }
                }
            }
        });

        // Set up periodic redraw for indicator backgrounds (shared helper, idempotent)
        ensure_indicator_background_timer(&panel, &background_area);

        // Create overlay to stack background and widget
        let overlay = Overlay::new();
        overlay.set_child(Some(&background_area));

        // Make the widget transparent so the background shows through
        widget.add_css_class("transparent-background");
        overlay.add_overlay(&widget);

        // Create frame for selection visual feedback
        // Note: Corner radius is handled by Cairo rendering in background_area.set_draw_func
        let frame = Frame::new(None);
        frame.set_child(Some(&overlay));
        frame.set_size_request(width, height);

        // Apply corner radius clipping via CSS (shared helper, one provider per panel)
        {
            let radius = panel.blocking_read().corner_radius;
            apply_corner_radius_css(&frame, &panel_id, radius);
        }

        // Setup drag-and-drop and selection - returns context popover for global handler
        let context_popover = self.setup_panel_interaction(&frame, &widget, panel.clone());

        // Add to container
        self.container.put(&frame, x as f64, y as f64);

        // Mark cells as occupied (only if panel participates in collision detection)
        let ignore_collision = panel.blocking_read().ignore_collision;
        if !ignore_collision {
            for dx in 0..geometry.width {
                for dy in 0..geometry.height {
                    self.occupied_cells
                        .borrow_mut()
                        .insert((geometry.x + dx, geometry.y + dy));
                }
            }
        }

        // Store panel state with context popover for global right-click handler
        self.panel_states.borrow_mut().insert(
            panel_id.clone(),
            PanelState {
                widget: widget.clone(),
                frame: frame.clone(),
                panel: panel.clone(),
                selected: false,
                background_area: background_area.clone(),
                context_popover: Some(context_popover),
            },
        );

        self.panels.borrow_mut().push(panel);

        // Update container size to fit all content (enables scrolling for off-screen panels)
        self.update_content_bounds();
    }

    /// Reorder all panel widgets in the container based on their z_index.
    /// Panels with lower z_index are placed first (behind), higher z_index on top.
    pub fn reorder_panels_by_z_index(&self) {
        // Collect panel IDs with their z_index and current positions
        let mut panel_info: Vec<(String, i32, f64, f64)> = Vec::new();
        let states = self.panel_states.borrow();
        let config = self.config.borrow();

        for (panel_id, state) in states.iter() {
            let panel_guard = state.panel.blocking_read();
            let z_index = panel_guard.z_index;
            let x = panel_guard.geometry.x as f64 * (config.cell_width + config.spacing) as f64;
            let y = panel_guard.geometry.y as f64 * (config.cell_height + config.spacing) as f64;
            panel_info.push((panel_id.clone(), z_index, x, y));
        }

        // Sort by z_index (ascending - lower z_index first means behind)
        panel_info.sort_by_key(|(_, z, _, _)| *z);

        drop(config);
        drop(states);

        // Re-add frames in z-order (removing and re-adding changes stacking order)
        let states = self.panel_states.borrow();
        for (panel_id, _, x, y) in panel_info {
            if let Some(state) = states.get(&panel_id) {
                // Remove and re-add at same position to change stacking order
                self.container.remove(&state.frame);
                self.container.put(&state.frame, x, y);
            }
        }
    }

    /// Setup panel interaction (selection and drag) - returns context popover
    fn setup_panel_interaction(
        &self,
        frame: &Frame,
        _widget: &Widget,
        panel: Arc<RwLock<Panel>>,
    ) -> PopoverMenu {
        let panel_id = panel.blocking_read().id.clone();

        // Click for selection (Ctrl+Click for multi-select)
        let gesture_click = gtk4::GestureClick::new();
        gesture_click.set_button(1); // Left button only
        let panel_states = self.panel_states.clone();
        let selected_panels = self.selected_panels.clone();
        let panel_id_clone = panel_id.clone();
        let frame_clone = frame.clone();

        gesture_click.connect_pressed(move |gesture, _, _, _| {
            let modifiers = gesture.current_event_state();
            let ctrl_pressed = modifiers.contains(ModifierType::CONTROL_MASK);

            let mut states = panel_states.borrow_mut();
            let mut selected = selected_panels.borrow_mut();

            if ctrl_pressed {
                // Toggle selection
                if selected.contains(&panel_id_clone) {
                    selected.remove(&panel_id_clone);
                    if let Some(state) = states.get_mut(&panel_id_clone) {
                        state.selected = false;
                        frame_clone.remove_css_class("selected");
                    }
                } else {
                    selected.insert(panel_id_clone.clone());
                    if let Some(state) = states.get_mut(&panel_id_clone) {
                        state.selected = true;
                        frame_clone.add_css_class("selected");
                    }
                }
            } else {
                // If clicking on an already-selected panel that's part of a multi-selection,
                // keep the current selection (to allow dragging multiple panels)
                // Otherwise, clear other selections and select only this panel
                if !selected.contains(&panel_id_clone) || selected.len() == 1 {
                    // Clear other selections
                    for (id, state) in states.iter_mut() {
                        if state.selected && id != &panel_id_clone {
                            state.selected = false;
                            state.frame.remove_css_class("selected");
                        }
                    }
                    selected.clear();

                    // Select this panel
                    selected.insert(panel_id_clone.clone());
                    if let Some(state) = states.get_mut(&panel_id_clone) {
                        state.selected = true;
                        frame_clone.add_css_class("selected");
                    }
                }
                // else: panel is already selected in a multi-selection, keep it as-is
            }
        });

        frame.add_controller(gesture_click);

        // Setup context menu and get popover for global handler
        let panel_clone = panel.clone();
        let panel_id_clone2 = panel_id.clone();
        let frame_widget: Widget = frame.clone().upcast();
        let popover = self.setup_context_menu(&frame_widget, panel_clone, panel_id_clone2);

        // Drag gesture
        self.setup_drag_gesture(frame, panel);

        popover
    }

    /// Setup context menu for panel - returns PopoverMenu for global handler
    fn setup_context_menu(
        &self,
        widget: &Widget,
        panel: Arc<RwLock<Panel>>,
        panel_id: String,
    ) -> PopoverMenu {
        use gtk4::gio;

        let menu = create_panel_context_menu();
        let popover = PopoverMenu::from_model(Some(&menu));
        popover.set_parent(widget);
        popover.set_has_arrow(false);

        // Ensure popover is unparented when widget is destroyed to avoid GTK warnings
        let popover_weak = popover.downgrade();
        widget.connect_destroy(move |_| {
            if let Some(p) = popover_weak.upgrade() {
                // Defer unparent to avoid re-entrancy during widget teardown
                gtk4::glib::idle_add_local_once(move || {
                    p.unparent();
                });
            }
        });

        // Setup action group for this panel
        let action_group = gio::SimpleActionGroup::new();
        add_next_theme_action(&action_group, &popover, &panel);

        // Properties dialog
        let tree_action = gio::SimpleAction::new("properties", None);
        let panel_tree = panel.clone();
        let anchor_tree = widget.clone();
        tree_action.connect_activate(move |_, _| {
            crate::ui::config_tree::open_tree_properties(&panel_tree, &anchor_tree);
        });
        action_group.add_action(&tree_action);

        // Copy Style action
        let panel_copy_style = panel.clone();
        let copy_style_action = gio::SimpleAction::new("copy_style", None);
        copy_style_action.connect_activate(move |_, _| {
            info!("Copying panel style");
            let panel_guard = panel_copy_style.blocking_read();
            use crate::ui::{PanelStyle, CLIPBOARD};

            // Filter out source-specific config keys
            let mut displayer_config = panel_guard.config.clone();
            filter_source_config_keys(&mut displayer_config);

            let style = PanelStyle {
                background: panel_guard.background.clone(),
                corner_radius: panel_guard.corner_radius,
                border: panel_guard.border.clone(),
                displayer_config,
            };

            if let Ok(mut clipboard) = CLIPBOARD.lock() {
                clipboard.copy_panel_style(style);
                info!("Panel style copied to clipboard");
            }
        });
        action_group.add_action(&copy_style_action);

        // Paste Style action
        let panel_paste_style = panel.clone();
        let panel_states_paste = self.panel_states.clone();
        let on_change_paste = self.on_change.clone();
        let drop_zone_paste = self.drop_zone_layer.clone();
        let paste_style_action = gio::SimpleAction::new("paste_style", None);
        paste_style_action.connect_activate(move |_, _| {
            use crate::ui::CLIPBOARD;

            if let Ok(clipboard) = CLIPBOARD.lock() {
                if let Some(style) = clipboard.paste_panel_style() {
                    info!("Pasting panel style");

                    // Apply style and get panel ID, then drop the lock before calling callbacks
                    let panel_id = {
                        let mut panel_guard = panel_paste_style.blocking_write();
                        // Apply the style
                        panel_guard.background = style.background;
                        panel_guard.corner_radius = style.corner_radius;
                        panel_guard.border = style.border;

                        // Merge displayer config (keep source-specific configs)
                        for (key, value) in style.displayer_config {
                            panel_guard.config.insert(key, value);
                        }

                        // Apply config to displayer (clone config to avoid borrow conflict)
                        let config_clone = panel_guard.config.clone();
                        let _ = panel_guard.displayer.apply_config(&config_clone);

                        panel_guard.id.clone()
                    }; // panel_guard dropped here

                    // Trigger redraw (after releasing panel lock)
                    if let Some(state) = panel_states_paste.borrow().get(&panel_id) {
                        state.background_area.queue_draw();
                        state.widget.queue_draw();
                    }

                    // Trigger on_change callback (after releasing panel lock to avoid deadlock)
                    if let Some(ref callback) = *on_change_paste.borrow() {
                        callback();
                    }

                    drop_zone_paste.queue_draw();
                    info!("Panel style pasted successfully");
                } else {
                    info!("No panel style in clipboard");
                }
            }
        });
        action_group.add_action(&paste_style_action);

        // Set as Default Style action
        let panel_set_default = panel.clone();
        let set_default_style_action = gio::SimpleAction::new("set_default_style", None);
        set_default_style_action.connect_activate(move |_, _| {
            use crate::config::DefaultsConfig;

            info!("Setting panel style as default");
            let panel_guard = panel_set_default.blocking_read();

            // Get the displayer ID and its typed config
            let displayer_id = panel_guard.displayer.id().to_string();

            // Get the displayer's typed config and convert to JSON Value
            // Use to_inner_value() to save just the config, not the enum wrapper
            let displayer_config =
                if let Some(typed_config) = panel_guard.displayer.get_typed_config() {
                    // Use to_inner_value() for consistent serialization format
                    typed_config.to_inner_value()
                } else {
                    // Fall back to HashMap config (filter out source-specific keys)
                    let mut config = panel_guard.config.clone();
                    filter_source_config_keys(&mut config);
                    serde_json::to_value(&config).ok()
                };

            drop(panel_guard);

            if let Some(config_value) = displayer_config {
                // Load current defaults, update, and save
                let mut defaults = DefaultsConfig::load();
                defaults.set_displayer_default(&displayer_id, config_value);

                match defaults.save() {
                    Ok(()) => {
                        info!("Default style saved for displayer: {}", displayer_id);
                    }
                    Err(e) => {
                        log::warn!("Failed to save default style: {}", e);
                    }
                }
            } else {
                log::warn!("Could not serialize displayer config for default style");
            }
        });
        action_group.add_action(&set_default_style_action);

        // Save to File action
        let panel_save_file = panel.clone();
        let container_for_save = self.container.clone();
        let save_to_file_action = gio::SimpleAction::new("save_to_file", None);
        save_to_file_action.connect_activate(move |_, _| {
            info!("Saving panel to file");

            // Get panel data (use blocking read to ensure we get the data)
            let panel_data = {
                let panel_guard = panel_save_file.blocking_read();
                panel_guard.to_data()
            };

            let data = panel_data;
            // Get the parent window
            if let Some(root) = container_for_save.root() {
                if let Some(window) = root.downcast_ref::<gtk4::Window>() {
                    let window_clone = window.clone();

                    gtk4::glib::MainContext::default().spawn_local(async move {
                        use gtk4::FileDialog;

                        // Get initial directory (config dir)
                        let initial_dir = directories::ProjectDirs::from(
                            "com",
                            "github.hilgardt_collab",
                            "rg-sens",
                        )
                        .map(|d| d.config_dir().to_path_buf())
                        .unwrap_or_else(|| std::path::PathBuf::from("/"));

                        // Create file filter for JSON files
                        let json_filter = gtk4::FileFilter::new();
                        json_filter.set_name(Some("JSON files"));
                        json_filter.add_pattern("*.json");

                        let all_filter = gtk4::FileFilter::new();
                        all_filter.set_name(Some("All files"));
                        all_filter.add_pattern("*");

                        let filters = gio::ListStore::new::<gtk4::FileFilter>();
                        filters.append(&json_filter);
                        filters.append(&all_filter);

                        // Suggest a filename based on panel id
                        let suggested_name = format!("panel_{}.json", data.id.replace("-", "_"));

                        let file_dialog = FileDialog::builder()
                            .title("Save Panel to File")
                            .modal(true)
                            .initial_folder(&gio::File::for_path(&initial_dir))
                            .initial_name(&suggested_name)
                            .filters(&filters)
                            .default_filter(&json_filter)
                            .build();

                        match file_dialog.save_future(Some(&window_clone)).await {
                            Ok(file) => {
                                if let Some(path) = file.path() {
                                    info!("Saving panel to {:?}", path);

                                    // Serialize panel data to JSON
                                    match serde_json::to_string_pretty(&data) {
                                        Ok(json) => match std::fs::write(&path, json) {
                                            Ok(()) => {
                                                info!("Panel saved successfully to {:?}", path);
                                            }
                                            Err(e) => {
                                                log::warn!("Failed to write panel file: {}", e);
                                            }
                                        },
                                        Err(e) => {
                                            log::warn!("Failed to serialize panel data: {}", e);
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                info!("Save panel dialog cancelled or failed: {}", e);
                            }
                        }
                    });
                }
            }
        });
        action_group.add_action(&save_to_file_action);

        // Delete action - deletes all selected panels
        let panel_id_clone2 = panel_id.clone();
        let selected_panels_delete = self.selected_panels.clone();
        let panel_states_clone = self.panel_states.clone();
        let occupied_cells_clone = self.occupied_cells.clone();
        let container_clone = self.container.clone();
        let on_change_clone = self.on_change.clone();
        let panels_clone = self.panels.clone();
        let delete_action = gio::SimpleAction::new("delete", None);
        delete_action.connect_activate(move |_, _| {
            // Get all selected panels, or just the clicked panel if none selected
            let selected = selected_panels_delete.borrow();
            let panel_ids: Vec<String> =
                if selected.is_empty() || !selected.contains(&panel_id_clone2) {
                    vec![panel_id_clone2.clone()]
                } else {
                    selected.iter().cloned().collect()
                };
            let count = panel_ids.len();
            drop(selected);

            info!("Delete requested for {} panel(s)", count);

            // Show confirmation dialog
            use gtk4::AlertDialog;
            let dialog = AlertDialog::builder()
                .message(format!(
                    "Delete {} Panel{}?",
                    count,
                    if count > 1 { "s" } else { "" }
                ))
                .detail(format!(
                    "This will permanently delete the selected panel{}.",
                    if count > 1 { "s" } else { "" }
                ))
                .modal(true)
                .buttons(vec!["Cancel", "Delete"])
                .default_button(0)
                .cancel_button(0)
                .build();

            let selected_panels_for_delete = selected_panels_delete.clone();
            let panel_states_for_delete = panel_states_clone.clone();
            let occupied_cells_for_delete = occupied_cells_clone.clone();
            let container_for_delete = container_clone.clone();
            let on_change_for_delete = on_change_clone.clone();
            let panels_for_delete = panels_clone.clone();

            // We need a parent window for the dialog - get it from the container
            if let Some(root) = container_clone.root() {
                if let Some(window) = root.downcast_ref::<gtk4::Window>() {
                    dialog.choose(
                        Some(window),
                        gtk4::gio::Cancellable::NONE,
                        move |response| {
                            if let Ok(1) = response {
                                // Delete button clicked
                                delete_selected_panels(
                                    &panel_ids,
                                    &selected_panels_for_delete,
                                    &panel_states_for_delete,
                                    &occupied_cells_for_delete,
                                    &container_for_delete,
                                    &panels_for_delete,
                                    &on_change_for_delete,
                                );
                            }
                        },
                    );
                }
            }
        });
        action_group.add_action(&delete_action);

        widget.insert_action_group("panel", Some(&action_group));

        // Return popover for global right-click handler (no per-panel gesture)
        popover
    }

    /// Setup drag gesture for a panel
    fn setup_drag_gesture(&self, frame: &Frame, panel: Arc<RwLock<Panel>>) {
        let drag_gesture = GestureDrag::new();
        drag_gesture.set_button(1);

        let config = self.config.clone();
        let selected_panels = self.selected_panels.clone();
        let panel_states = self.panel_states.clone();
        let occupied_cells = self.occupied_cells.clone();
        let drag_preview_cells = self.drag_preview_cells.clone();
        let is_dragging = self.is_dragging.clone();
        let drop_zone_layer = self.drop_zone_layer.clone();

        let panel_id = panel.blocking_read().id.clone();

        // Store initial positions and the ID of the panel being dragged
        let initial_positions: Rc<RefCell<HashMap<String, (f64, f64)>>> =
            Rc::new(RefCell::new(HashMap::new()));
        let initial_positions_clone = initial_positions.clone();
        let dragged_panel_id: Rc<RefCell<String>> = Rc::new(RefCell::new(String::new()));
        // Cache panel geometries at drag begin to avoid blocking reads during drag
        let cached_geometries: Rc<RefCell<HashMap<String, crate::core::PanelGeometry>>> =
            Rc::new(RefCell::new(HashMap::new()));
        // Cache ignore_collision flags to avoid blocking reads during drag_end
        let cached_ignore_collision: Rc<RefCell<HashMap<String, bool>>> =
            Rc::new(RefCell::new(HashMap::new()));

        // Clone for drag_begin closure
        let selected_panels_begin = selected_panels.clone();
        let panel_states_begin = panel_states.clone();
        let is_dragging_begin = is_dragging.clone();
        let drop_zone_begin = drop_zone_layer.clone();
        let panel_id_for_drag_begin = panel_id.clone();
        let dragged_panel_id_begin = dragged_panel_id.clone();
        let cached_geometries_begin = cached_geometries.clone();
        let cached_ignore_collision_begin = cached_ignore_collision.clone();

        drag_gesture.connect_drag_begin(move |gesture, _, _| {
            // Enable grid visualization
            *is_dragging_begin.borrow_mut() = true;
            drop_zone_begin.queue_draw();

            // Store which panel is being dragged
            *dragged_panel_id_begin.borrow_mut() = panel_id_for_drag_begin.clone();

            // Check if Ctrl is held (for multi-select drag)
            let modifiers = gesture.current_event_state();
            let ctrl_pressed = modifiers.contains(gtk4::gdk::ModifierType::CONTROL_MASK);

            // Ensure the dragged panel is in the selected set
            let mut selected = selected_panels_begin.borrow_mut();
            let mut states = panel_states_begin.borrow_mut();

            if !selected.contains(&panel_id_for_drag_begin) {
                if ctrl_pressed && !selected.is_empty() {
                    // Ctrl is held and there are already selected panels - ADD this panel to selection
                    selected.insert(panel_id_for_drag_begin.clone());
                    if let Some(state) = states.get_mut(&panel_id_for_drag_begin) {
                        state.selected = true;
                        state.frame.add_css_class("selected");
                    }
                } else {
                    // No Ctrl or no existing selection - clear and select only this panel

                    // Deselect all other panels
                    for (id, state) in states.iter_mut() {
                        if selected.contains(id) {
                            state.selected = false;
                            state.frame.remove_css_class("selected");
                        }
                    }
                    selected.clear();

                    // Select the dragged panel
                    selected.insert(panel_id_for_drag_begin.clone());
                    if let Some(state) = states.get_mut(&panel_id_for_drag_begin) {
                        state.selected = true;
                        state.frame.add_css_class("selected");
                    }
                }
            }

            // Store initial positions and cache geometries of all selected panels
            let mut positions = initial_positions_clone.borrow_mut();
            let mut geometries = cached_geometries_begin.borrow_mut();
            let mut ignore_collision_cache = cached_ignore_collision_begin.borrow_mut();
            positions.clear();
            geometries.clear();
            ignore_collision_cache.clear();

            for id in selected.iter() {
                if let Some(state) = states.get(id) {
                    if let Some(parent) = state.frame.parent() {
                        if let Ok(fixed) = parent.downcast::<Fixed>() {
                            let pos = fixed.child_position(&state.frame);
                            positions.insert(id.clone(), pos);
                        }
                    }
                    // Cache the geometry and ignore_collision at drag begin to avoid blocking reads during drag
                    // Use blocking_read here since drag_begin only happens once (not at 60fps)
                    let panel_guard = state.panel.blocking_read();
                    geometries.insert(id.clone(), panel_guard.geometry);
                    ignore_collision_cache.insert(id.clone(), panel_guard.ignore_collision);
                }
            }
        });

        let initial_positions_clone2 = initial_positions.clone();
        let _frame_clone = frame.clone();

        // Clone for drag_update closure
        let config_for_update = config.clone();
        let selected_panels_update = selected_panels.clone();
        let drag_preview_cells_update = drag_preview_cells.clone();
        let drop_zone_layer_update = drop_zone_layer.clone();
        let dragged_panel_id_update = dragged_panel_id.clone();
        let cached_geometries_update = cached_geometries.clone();

        drag_gesture.connect_drag_update(move |_, offset_x, offset_y| {
            let config = config_for_update.borrow();
            let positions = initial_positions_clone2.borrow();
            let selected = selected_panels_update.borrow();
            let dragged_id = dragged_panel_id_update.borrow();
            let geometries = cached_geometries_update.borrow();

            // Calculate preview positions for ALL selected panels
            let mut preview_rects = Vec::new();

            // Get the dragged panel's initial position to use as reference
            if let Some((dragged_orig_x, dragged_orig_y)) = positions.get(&*dragged_id) {
                // Calculate where the dragged panel would be
                let dragged_new_x = dragged_orig_x + offset_x;
                let dragged_new_y = dragged_orig_y + offset_y;

                // Calculate grid position of dragged panel
                let dragged_grid_x = ((dragged_new_x + config.cell_width as f64 / 2.0)
                    / (config.cell_width + config.spacing) as f64)
                    .floor() as i32;
                let dragged_grid_y = ((dragged_new_y + config.cell_height as f64 / 2.0)
                    / (config.cell_height + config.spacing) as f64)
                    .floor() as i32;

                // Get the dragged panel's original grid position from cache
                let dragged_panel_orig_grid = if let Some(geom) = geometries.get(&*dragged_id) {
                    (geom.x as i32, geom.y as i32)
                } else {
                    (0, 0)
                };

                // Calculate the grid offset from original position
                let grid_offset_x = dragged_grid_x - dragged_panel_orig_grid.0;
                let grid_offset_y = dragged_grid_y - dragged_panel_orig_grid.1;

                // Apply this offset to all selected panels using cached geometries
                for id in selected.iter() {
                    if let Some(geom) = geometries.get(id) {
                        log::debug!(
                            "[DRAG] Panel {} drag preview using cached geometry {}x{} at ({},{})",
                            id,
                            geom.width,
                            geom.height,
                            geom.x,
                            geom.y
                        );

                        // Calculate new grid position
                        let new_grid_x = (geom.x as i32 + grid_offset_x).max(0) as u32;
                        let new_grid_y = (geom.y as i32 + grid_offset_y).max(0) as u32;

                        preview_rects.push((new_grid_x, new_grid_y, geom.width, geom.height));
                    }
                }
            }

            // Update preview and redraw
            let mut preview_cells = drag_preview_cells_update.borrow_mut();
            if *preview_cells != preview_rects {
                *preview_cells = preview_rects;
                drop(preview_cells);
                drop_zone_layer_update.queue_draw();
            }
        });

        let _panel_id_clone = panel_id.clone();

        // Clone for drag_end closure
        let config_for_end = config.clone();
        let selected_panels_end = selected_panels.clone();
        let panel_states_end = panel_states.clone();
        let occupied_cells_end = occupied_cells.clone();
        let drag_preview_cells_end = drag_preview_cells.clone();
        let is_dragging_end = is_dragging.clone();
        let drop_zone_layer_end = drop_zone_layer.clone();
        let on_change_end = self.on_change.clone();
        let container_for_copy = self.container.clone();
        let panels_for_copy = self.panels.clone();
        let cached_geometries_end = cached_geometries.clone();
        let cached_ignore_collision_end = cached_ignore_collision.clone();
        let app_config_for_copy = self.app_config.clone();

        drag_gesture.connect_drag_end(move |gesture, offset_x, offset_y| {
            let config = config_for_end.borrow();
            let selected = selected_panels_end.borrow();
            let states = panel_states_end.borrow();
            let mut occupied = occupied_cells_end.borrow_mut();
            let positions = initial_positions.borrow();
            let cached_geoms = cached_geometries_end.borrow();
            let cached_ignore = cached_ignore_collision_end.borrow();

            // Check if Ctrl key is held (copy mode)
            let modifiers = gesture.current_event_state();
            let is_copy_mode = modifiers.contains(gtk4::gdk::ModifierType::CONTROL_MASK);

            // Phase 1: Clear current occupied cells for ALL selected panels (only if moving, not copying)
            // Panels with ignore_collision don't participate in collision detection
            // Use cached values from drag_begin to avoid blocking reads
            if !is_copy_mode {
                for id in selected.iter() {
                    if states.contains_key(id) {
                        // Use cached ignore_collision and geometry from drag_begin
                        let ignore_collision = cached_ignore.get(id).copied().unwrap_or(false);
                        if !ignore_collision {
                            if let Some(geom) = cached_geoms.get(id) {
                                for dx in 0..geom.width {
                                    for dy in 0..geom.height {
                                        occupied.remove(&(geom.x + dx, geom.y + dy));
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Phase 2: Calculate new positions for ALL selected panels and check for ANY collisions
            let mut new_positions: Vec<(String, u32, u32, f64, f64)> = Vec::new();
            let mut group_has_collision = false;

            // Get container dimensions for bounds checking
            let (available_cols, available_rows) = if let Some(state) = states.values().next() {
                if let Some(parent) = state.frame.parent() {
                    if let Ok(fixed) = parent.downcast::<Fixed>() {
                        let container_width = fixed.width() as f64;
                        let container_height = fixed.height() as f64;
                        (
                            (container_width / (config.cell_width + config.spacing) as f64).floor() as u32,
                            (container_height / (config.cell_height + config.spacing) as f64).floor() as u32,
                        )
                    } else {
                        (config.columns, config.rows)
                    }
                } else {
                    (config.columns, config.rows)
                }
            } else {
                (config.columns, config.rows)
            };

            // Calculate new positions and check collisions.
            // First pass: compute each panel's ideal (unclamped) grid position so
            // the group's relative layout is preserved.
            let mut ideal_positions: Vec<(String, i64, i64)> = Vec::new();
            let mut group_min = (i64::MAX, i64::MAX);
            let mut group_max = (i64::MIN, i64::MIN);
            for id in selected.iter() {
                if states.contains_key(id) {
                    let (orig_x, orig_y) = positions.get(id).unwrap_or(&(0.0, 0.0));
                    let final_x = orig_x + offset_x;
                    let final_y = orig_y + offset_y;

                    // Calculate grid position from final position
                    let grid_x = ((final_x + config.cell_width as f64 / 2.0)
                        / (config.cell_width + config.spacing) as f64)
                        .floor() as i64;
                    let grid_y = ((final_y + config.cell_height as f64 / 2.0)
                        / (config.cell_height + config.spacing) as f64)
                        .floor() as i64;

                    group_min.0 = group_min.0.min(grid_x);
                    group_min.1 = group_min.1.min(grid_y);
                    group_max.0 = group_max.0.max(grid_x);
                    group_max.1 = group_max.1.max(grid_y);
                    ideal_positions.push((id.clone(), grid_x, grid_y));
                }
            }

            // Clamp the GROUP's translation once instead of clamping each panel's
            // origin independently (which collapsed group members onto the same
            // edge cell, creating persisted overlaps). If the group is larger than
            // the grid, keeping origins non-negative takes priority.
            let last_col = available_cols.saturating_sub(1) as i64;
            let last_row = available_rows.saturating_sub(1) as i64;
            let mut shift_x = 0i64;
            let mut shift_y = 0i64;
            if group_max.0 > last_col {
                shift_x = last_col - group_max.0;
            }
            if group_min.0 + shift_x < 0 {
                shift_x = -group_min.0;
            }
            if group_max.1 > last_row {
                shift_y = last_row - group_max.1;
            }
            if group_min.1 + shift_y < 0 {
                shift_y = -group_min.1;
            }

            for (id, ideal_x, ideal_y) in ideal_positions {
                let grid_x = (ideal_x + shift_x).max(0) as u32;
                let grid_y = (ideal_y + shift_y).max(0) as u32;

                // Check if this panel would collide (skip for panels with ignore_collision)
                // Use cached values from drag_begin to avoid blocking reads
                let ignore_collision = cached_ignore.get(&id).copied().unwrap_or(false);
                if let Some(geom) = cached_geoms.get(&id) {
                    if !ignore_collision {
                        for dx in 0..geom.width {
                            for dy in 0..geom.height {
                                let cell = (grid_x + dx, grid_y + dy);
                                if occupied.contains(&cell) {
                                    group_has_collision = true;
                                    break;
                                }
                            }
                            if group_has_collision {
                                break;
                            }
                        }
                    }

                    // Calculate snapped pixel position
                    let snapped_x = grid_x as f64 * (config.cell_width + config.spacing) as f64;
                    let snapped_y = grid_y as f64 * (config.cell_height + config.spacing) as f64;

                    new_positions.push((id, grid_x, grid_y, snapped_x, snapped_y));
                }
            }

            // Phase 3: Apply movement/copy based on collision check
            if group_has_collision {
                // Restore ALL panels to original positions (only needed in move mode)
                // Only restore cells for panels that participate in collision detection
                // Use cached values from drag_begin to avoid blocking reads
                if !is_copy_mode {
                    for id in selected.iter() {
                        if states.contains_key(id) {
                            let ignore_collision = cached_ignore.get(id).copied().unwrap_or(false);
                            if !ignore_collision {
                                if let Some(geom) = cached_geoms.get(id) {
                                    // Restore occupied cells
                                    for dx in 0..geom.width {
                                        for dy in 0..geom.height {
                                            occupied.insert((geom.x + dx, geom.y + dy));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else if is_copy_mode {
                // COPY MODE: Create duplicates of panels at new positions
                drop(states); // Release borrow before creating new panels
                drop(selected);
                drop(occupied);

                use crate::core::Panel;

                for (old_id, grid_x, grid_y, _snapped_x, _snapped_y) in new_positions {
                    // Get the original panel to copy from
                    let panel_states_read = panel_states_end.borrow();
                    if let Some(state) = panel_states_read.get(&old_id) {
                        let original_panel = state.panel.clone();
                        drop(panel_states_read);

                        // Read original panel data using blocking_read since copy is a
                        // one-time user action (not a hot path like drag_update).
                        // try_read() would silently skip the copy if the update manager
                        // briefly holds the write lock during a panel update cycle.
                        let (source_meta, displayer_id, config, background, corner_radius, border, geometry_size, scale, translate_x, translate_y, z_index, ignore_collision, panel_data) = {
                            let panel_guard = original_panel.blocking_read();
                            (
                                panel_guard.source.metadata().clone(),
                                panel_guard.displayer.id().to_string(),
                                panel_guard.config.clone(),
                                panel_guard.background.clone(),
                                panel_guard.corner_radius,
                                panel_guard.border.clone(),
                                (panel_guard.geometry.width, panel_guard.geometry.height),
                                panel_guard.scale,
                                panel_guard.translate_x,
                                panel_guard.translate_y,
                                panel_guard.z_index,
                                panel_guard.ignore_collision,
                                panel_guard.data.clone(),
                            )
                        };

                        // Generate unique ID for the copy
                        let new_id = format!("panel_{}", uuid::Uuid::new_v4());

                        // Create new panel with copied configuration
                        use crate::core::PanelGeometry;
                        let registry = crate::core::global_registry();
                        if let Ok(new_source) = registry.create_source(&source_meta.id) {
                            if let Ok(new_displayer) = registry.create_displayer(&displayer_id) {
                                let geometry = PanelGeometry {
                                    x: grid_x,
                                    y: grid_y,
                                    width: geometry_size.0,
                                    height: geometry_size.1,
                                };

                                let mut new_panel = Panel::new(
                                    new_id.clone(),
                                    geometry,
                                    new_source,
                                    new_displayer,
                                );

                                // Set the background, corner radius, border, scale, offset, z_index, and ignore_collision
                                new_panel.background = background;
                                new_panel.corner_radius = corner_radius;
                                new_panel.border = border;
                                new_panel.scale = scale;
                                new_panel.translate_x = translate_x;
                                new_panel.translate_y = translate_y;
                                new_panel.z_index = z_index;
                                new_panel.ignore_collision = ignore_collision;
                                new_panel.data = panel_data;

                                let new_panel = Arc::new(RwLock::new(new_panel));

                                // Apply the copied configuration
                                {
                                    let mut new_panel_guard = new_panel.blocking_write();
                                    let _ = new_panel_guard.apply_config(config);
                                }

                                // Add the copied panel to the grid
                                // Add to panels list
                                panels_for_copy.borrow_mut().push(new_panel.clone());

                                // Register with update manager so the panel gets periodic updates
                                if let Some(update_manager) = crate::core::global_update_manager() {
                                    update_manager.queue_add_panel(new_panel.clone());
                                }

                                // Mark new cells as occupied (only if panel participates in collision detection)
                                if !ignore_collision {
                                    let mut occupied_write = occupied_cells_end.borrow_mut();
                                    for dx in 0..geometry_size.0 {
                                        for dy in 0..geometry_size.1 {
                                            occupied_write.insert((grid_x + dx, grid_y + dy));
                                        }
                                    }
                                    drop(occupied_write);
                                }

                                // Create UI for the copied panel
                                let config_read = config_for_end.borrow();
                                let x = grid_x as i32 * (config_read.cell_width + config_read.spacing);
                                let y = grid_y as i32 * (config_read.cell_height + config_read.spacing);
                                let width = geometry_size.0 as i32 * config_read.cell_width
                                    + (geometry_size.0 as i32 - 1) * config_read.spacing;
                                let height = geometry_size.1 as i32 * config_read.cell_height
                                    + (geometry_size.1 as i32 - 1) * config_read.spacing;
                                drop(config_read);

                                // Create displayer widget
                                let widget = {
                                    let panel_guard = new_panel.blocking_read();
                                    panel_guard.displayer.create_widget()
                                };
                                widget.set_size_request(width, height);

                                // For clock displayers, add click handler for alarm/timer management
                                attach_clock_click_handler(&widget, &new_panel, &displayer_id);

                                // Create background drawing area
                                use gtk4::DrawingArea;
                                let background_area = DrawingArea::new();
                                background_area.set_size_request(width, height);

                                // Setup background rendering
                                let panel_clone_bg = new_panel.clone();
                                let app_config_bg = app_config_for_copy.clone();
                                let background_area_weak = background_area.downgrade();
                                background_area.set_draw_func(move |_, cr, w, h| {
                                    match panel_clone_bg.try_read() {
                                        Ok(panel_guard) => {
                                            let width = w as f64;
                                            let height = h as f64;
                                            let radius = panel_guard.corner_radius.min(width / 2.0).min(height / 2.0);

                                            // Create rounded rectangle path
                                            cr.new_path();
                                            if radius > 0.0 {
                                                cr.arc(radius, radius, radius, std::f64::consts::PI, 3.0 * std::f64::consts::PI / 2.0);
                                                cr.arc(width - radius, radius, radius, 3.0 * std::f64::consts::PI / 2.0, 0.0);
                                                cr.arc(width - radius, height - radius, radius, 0.0, std::f64::consts::PI / 2.0);
                                                cr.arc(radius, height - radius, radius, std::f64::consts::PI / 2.0, std::f64::consts::PI);
                                                cr.close_path();
                                            } else {
                                                cr.rectangle(0.0, 0.0, width, height);
                                            }

                                            // Render background with clipping
                                            cr.save().ok();
                                            cr.clip();
                                            let source_values = panel_guard.source.get_values();
                                            let theme = app_config_bg
                        .borrow()
                        .resolve_theme_for(&panel_guard.theme_ref(), panel_guard.group_id());
                                            if let Err(e) = crate::ui::render_background_with_source_and_theme(cr, &panel_guard.background, width, height, &source_values, Some(&theme)) {
                                                log::warn!("Failed to render background: {}", e);
                                            }
                                            cr.restore().ok();

                                            // Render border if enabled
                                            if panel_guard.border.enabled {
                                                if radius > 0.0 {
                                                    cr.arc(radius, radius, radius, std::f64::consts::PI, 3.0 * std::f64::consts::PI / 2.0);
                                                    cr.arc(width - radius, radius, radius, 3.0 * std::f64::consts::PI / 2.0, 0.0);
                                                    cr.arc(width - radius, height - radius, radius, 0.0, std::f64::consts::PI / 2.0);
                                                    cr.arc(radius, height - radius, radius, std::f64::consts::PI / 2.0, std::f64::consts::PI);
                                                    cr.close_path();
                                                } else {
                                                    cr.rectangle(0.0, 0.0, width, height);
                                                }
                                                panel_guard.border.color.apply_to_cairo(cr);
                                                cr.set_line_width(panel_guard.border.width);
                                                cr.stroke().ok();
                                            }
                                        }
                                        Err(_) => {
                                            // Lock contention - schedule a retry on next frame
                                            log::debug!("Skipped background render due to lock contention, scheduling retry");
                                            if let Some(bg_area) = background_area_weak.upgrade() {
                                                gtk4::glib::idle_add_local_once(move || {
                                                    bg_area.queue_draw();
                                                });
                                            }
                                        }
                                    }
                                });

                                // Create overlay to stack background and widget
                                use gtk4::Overlay;
                                let overlay = Overlay::new();
                                overlay.set_child(Some(&background_area));

                                // Make the widget transparent so the background shows through
                                widget.add_css_class("transparent-background");
                                overlay.add_overlay(&widget);

                                // Create frame for selection visual feedback
                                // Note: Corner radius is handled by Cairo rendering in background_area.set_draw_func
                                use gtk4::Frame;
                                let frame = Frame::new(None);
                                frame.set_child(Some(&overlay));
                                frame.set_size_request(width, height);

                                // Widget-level corner-radius clip + indicator background timer
                                // (shared helpers; the copy paths previously skipped both)
                                apply_corner_radius_css(&frame, &new_id, corner_radius);
                                ensure_indicator_background_timer(&new_panel, &background_area);

                                // Store panel state first (context_popover added later)
                                panel_states_end.borrow_mut().insert(
                                    new_id.clone(),
                                    PanelState {
                                        widget: widget.clone(),
                                        frame: frame.clone(),
                                        panel: new_panel.clone(),
                                        selected: false,
                                        background_area: background_area.clone(),
                                        context_popover: None,
                                    },
                                );

                                // Set up interaction for the copied panel
                                // We inline the setup code since we can't call setup_panel_interaction(&self)

                                // Setup context menu
                                let panel_for_menu = new_panel.clone();
                                let frame_for_menu: Widget = frame.clone().upcast();
                                let panel_id_for_menu = new_id.clone();
                                let panel_states_for_menu = panel_states_end.clone();
                                let occupied_cells_for_menu = occupied_cells_end.clone();
                                let on_change_for_menu = on_change_end.clone();

                                // Create action group for context menu
                                use gtk4::gio;
                                let action_group = gio::SimpleActionGroup::new();

                                // Properties dialog
                                let tree_action = gio::SimpleAction::new("properties", None);
                                let panel_tree = panel_for_menu.clone();
                                let anchor_tree = frame_for_menu.clone();
                                tree_action.connect_activate(move |_, _| {
                                    crate::ui::config_tree::open_tree_properties(&panel_tree, &anchor_tree);
                                });
                                action_group.add_action(&tree_action);

                                // Delete action - deletes all selected panels
                                let delete_action = gio::SimpleAction::new("delete", None);
                                let panel_id_del = panel_id_for_menu.clone();
                                let selected_panels_del = selected_panels_end.clone();
                                let panel_states_del = panel_states_for_menu.clone();
                                let occupied_cells_del = occupied_cells_for_menu.clone();
                                let panels_del = panels_for_copy.clone();
                                let on_change_del = on_change_for_menu.clone();
                                let container_del = container_for_copy.clone();

                                delete_action.connect_activate(move |_, _| {
                                    use gtk4::AlertDialog;

                                    // Get all selected panels, or just the clicked panel if none selected
                                    let selected = selected_panels_del.borrow();
                                    let panel_ids: Vec<String> = if selected.is_empty() || !selected.contains(&panel_id_del) {
                                        vec![panel_id_del.clone()]
                                    } else {
                                        selected.iter().cloned().collect()
                                    };
                                    let count = panel_ids.len();
                                    drop(selected);

                                    log::info!("Delete requested for {} panel(s)", count);

                                    let dialog = AlertDialog::builder()
                                        .message(format!("Delete {} Panel{}?", count, if count > 1 { "s" } else { "" }))
                                        .detail(format!("This will permanently delete the selected panel{}.", if count > 1 { "s" } else { "" }))
                                        .modal(true)
                                        .buttons(vec!["Cancel", "Delete"])
                                        .default_button(0)
                                        .cancel_button(0)
                                        .build();

                                    let selected_panels_confirm = selected_panels_del.clone();
                                    let panel_states_confirm = panel_states_del.clone();
                                    let occupied_cells_confirm = occupied_cells_del.clone();
                                    let panels_confirm = panels_del.clone();
                                    let on_change_confirm = on_change_del.clone();
                                    let container_confirm = container_del.clone();

                                    // We need a window for the dialog - try to get it from the container
                                    if let Some(root) = container_del.root() {
                                        if let Some(window) = root.downcast_ref::<gtk4::Window>() {
                                            dialog.choose(Some(window), gtk4::gio::Cancellable::NONE, move |response| {
                                                if let Ok(1) = response {
                                                    delete_selected_panels(
                                                        &panel_ids,
                                                        &selected_panels_confirm,
                                                        &panel_states_confirm,
                                                        &occupied_cells_confirm,
                                                        &container_confirm,
                                                        &panels_confirm,
                                                        &on_change_confirm,
                                                    );
                                                }
                                            });
                                        }
                                    }
                                });
                                action_group.add_action(&delete_action);

                                frame_for_menu.insert_action_group("panel", Some(&action_group));

                                // Setup left-click selection gesture
                                use gtk4::GestureClick;
                                let gesture_click = GestureClick::new();
                                let panel_states_click = panel_states_end.clone();
                                let selected_panels_click = selected_panels_end.clone();
                                let panel_id_click = new_id.clone();
                                let frame_click = frame.clone();

                                gesture_click.connect_pressed(move |gesture, _, _, _| {
                                    use gtk4::gdk::ModifierType;
                                    let modifiers = gesture.current_event_state();
                                    let ctrl_pressed = modifiers.contains(ModifierType::CONTROL_MASK);

                                    let mut states = panel_states_click.borrow_mut();
                                    let mut selected = selected_panels_click.borrow_mut();

                                    if ctrl_pressed {
                                        // Toggle selection
                                        if selected.contains(&panel_id_click) {
                                            selected.remove(&panel_id_click);
                                            if let Some(state) = states.get_mut(&panel_id_click) {
                                                state.selected = false;
                                                frame_click.remove_css_class("selected");
                                            }
                                        } else {
                                            selected.insert(panel_id_click.clone());
                                            if let Some(state) = states.get_mut(&panel_id_click) {
                                                state.selected = true;
                                                frame_click.add_css_class("selected");
                                            }
                                        }
                                    } else {
                                        // If clicking on an already-selected panel that's part of a multi-selection,
                                        // keep the current selection (to allow dragging multiple panels)
                                        // Otherwise, clear other selections and select only this panel
                                        if !selected.contains(&panel_id_click) || selected.len() == 1 {
                                            // Clear other selections
                                            for (id, state) in states.iter_mut() {
                                                if state.selected && id != &panel_id_click {
                                                    state.selected = false;
                                                    state.frame.remove_css_class("selected");
                                                }
                                            }
                                            selected.clear();

                                            // Select this panel
                                            selected.insert(panel_id_click.clone());
                                            if let Some(state) = states.get_mut(&panel_id_click) {
                                                state.selected = true;
                                                frame_click.add_css_class("selected");
                                            }
                                        }
                                        // else: panel is already selected in a multi-selection, keep it as-is
                                    }
                                });

                                frame_for_menu.add_controller(gesture_click);

                                // Add Copy Style action
                                let copy_style_action = gio::SimpleAction::new("copy_style", None);
                                let panel_copy_style = new_panel.clone();
                                copy_style_action.connect_activate(move |_, _| {
                                    log::info!("Copying panel style");
                                    let panel_guard = panel_copy_style.blocking_read();
                                    use crate::ui::{PanelStyle, CLIPBOARD};

                                    let mut displayer_config = panel_guard.config.clone();
                                    filter_source_config_keys(&mut displayer_config);

                                    let style = PanelStyle {
                                        background: panel_guard.background.clone(),
                                        corner_radius: panel_guard.corner_radius,
                                        border: panel_guard.border.clone(),
                                        displayer_config,
                                    };

                                    if let Ok(mut clipboard) = CLIPBOARD.lock() {
                                        clipboard.copy_panel_style(style);
                                        log::info!("Panel style copied to clipboard");
                                    }
                                });
                                action_group.add_action(&copy_style_action);

                                // Set as Default Style action (self-contained; was missing
                                // from this duplication path, mirroring the creation path).
                                let set_default_style_action =
                                    gio::SimpleAction::new("set_default_style", None);
                                let panel_set_default = new_panel.clone();
                                set_default_style_action.connect_activate(move |_, _| {
                                    use crate::config::DefaultsConfig;
                                    let panel_guard = panel_set_default.blocking_read();
                                    let displayer_id = panel_guard.displayer.id().to_string();
                                    let displayer_config = if let Some(typed_config) =
                                        panel_guard.displayer.get_typed_config()
                                    {
                                        typed_config.to_inner_value()
                                    } else {
                                        let mut config = panel_guard.config.clone();
                                        filter_source_config_keys(&mut config);
                                        serde_json::to_value(&config).ok()
                                    };
                                    drop(panel_guard);
                                    if let Some(config_value) = displayer_config {
                                        let mut defaults = DefaultsConfig::load();
                                        defaults.set_displayer_default(&displayer_id, config_value);
                                        match defaults.save() {
                                            Ok(()) => log::info!(
                                                "Default style saved for displayer: {displayer_id}"
                                            ),
                                            Err(e) => log::warn!("Failed to save default style: {e}"),
                                        }
                                    } else {
                                        log::warn!(
                                            "Could not serialize displayer config for default style"
                                        );
                                    }
                                });
                                action_group.add_action(&set_default_style_action);

                                // Add Paste Style action
                                let paste_style_action = gio::SimpleAction::new("paste_style", None);
                                let panel_paste_style = new_panel.clone();
                                let panel_states_paste = panel_states_end.clone();
                                let on_change_paste = on_change_end.clone();
                                let drop_zone_paste = drop_zone_layer_end.clone();
                                paste_style_action.connect_activate(move |_, _| {
                                    use crate::ui::CLIPBOARD;

                                    if let Ok(clipboard) = CLIPBOARD.lock() {
                                        if let Some(style) = clipboard.paste_panel_style() {
                                            log::info!("Pasting panel style");

                                            // Apply style and get panel ID, then drop the lock before calling callbacks
                                            let panel_id = {
                                                let mut panel_guard = panel_paste_style.blocking_write();
                                                panel_guard.background = style.background;
                                                panel_guard.corner_radius = style.corner_radius;
                                                panel_guard.border = style.border;

                                                for (key, value) in style.displayer_config {
                                                    panel_guard.config.insert(key, value);
                                                }

                                                let config_clone = panel_guard.config.clone();
                                                let _ = panel_guard.displayer.apply_config(&config_clone);

                                                panel_guard.id.clone()
                                            }; // panel_guard dropped here

                                            // Trigger redraw (after releasing panel lock)
                                            if let Some(state) = panel_states_paste.borrow().get(&panel_id) {
                                                state.background_area.queue_draw();
                                                state.widget.queue_draw();
                                            }

                                            // Trigger on_change callback (after releasing panel lock to avoid deadlock)
                                            if let Some(ref callback) = *on_change_paste.borrow() {
                                                callback();
                                            }

                                            drop_zone_paste.queue_draw();
                                            log::info!("Panel style pasted successfully");
                                        } else {
                                            log::info!("No panel style in clipboard");
                                        }
                                    }
                                });
                                action_group.add_action(&paste_style_action);

                                // Add Save to File action
                                let save_to_file_action = gio::SimpleAction::new("save_to_file", None);
                                let panel_save_file = new_panel.clone();
                                let container_for_save = container_for_copy.clone();
                                save_to_file_action.connect_activate(move |_, _| {
                                    log::info!("Saving panel to file");

                                    let panel_data = {
                                        let panel_guard = panel_save_file.blocking_read();
                                        panel_guard.to_data()
                                    };

                                    let data = panel_data;
                                    if let Some(root) = container_for_save.root() {
                                        if let Some(window) = root.downcast_ref::<gtk4::Window>() {
                                            let window_clone = window.clone();

                                            gtk4::glib::MainContext::default().spawn_local(async move {
                                                use gtk4::FileDialog;

                                                let initial_dir = directories::ProjectDirs::from("com", "github.hilgardt_collab", "rg-sens")
                                                    .map(|d| d.config_dir().to_path_buf())
                                                    .unwrap_or_else(|| std::path::PathBuf::from("/"));

                                                let json_filter = gtk4::FileFilter::new();
                                                json_filter.set_name(Some("JSON files"));
                                                json_filter.add_pattern("*.json");

                                                let all_filter = gtk4::FileFilter::new();
                                                all_filter.set_name(Some("All files"));
                                                all_filter.add_pattern("*");

                                                let filters = gio::ListStore::new::<gtk4::FileFilter>();
                                                filters.append(&json_filter);
                                                filters.append(&all_filter);

                                                let suggested_name = format!("panel_{}.json", data.id.replace("-", "_"));

                                                let file_dialog = FileDialog::builder()
                                                    .title("Save Panel to File")
                                                    .modal(true)
                                                    .initial_folder(&gio::File::for_path(&initial_dir))
                                                    .initial_name(&suggested_name)
                                                    .filters(&filters)
                                                    .default_filter(&json_filter)
                                                    .build();

                                                match file_dialog.save_future(Some(&window_clone)).await {
                                                    Ok(file) => {
                                                        if let Some(path) = file.path() {
                                                            log::info!("Saving panel to {:?}", path);

                                                            match serde_json::to_string_pretty(&data) {
                                                                Ok(json) => {
                                                                    match std::fs::write(&path, json) {
                                                                        Ok(()) => {
                                                                            log::info!("Panel saved successfully to {:?}", path);
                                                                        }
                                                                        Err(e) => {
                                                                            log::warn!("Failed to write panel file: {}", e);
                                                                        }
                                                                    }
                                                                }
                                                                Err(e) => {
                                                                    log::warn!("Failed to serialize panel data: {}", e);
                                                                }
                                                            }
                                                        }
                                                    }
                                                    Err(e) => {
                                                        log::info!("Save panel dialog cancelled or failed: {}", e);
                                                    }
                                                }
                                            });
                                        }
                                    }
                                });
                                action_group.add_action(&save_to_file_action);

                                // Setup context menu popover (no per-panel gesture - global handler shows it).
                                // Reuse the shared menu model so a duplicated panel's menu
                                // can't drift from the creation path (it previously omitted
                                // "Set as Default Style").
                                use gtk4::PopoverMenu;
                                let menu = create_panel_context_menu();

                                let popover = PopoverMenu::from_model(Some(&menu));
                                popover.set_parent(&frame_for_menu);
                                popover.set_has_arrow(false);
                                add_next_theme_action(&action_group, &popover, &panel_for_menu);

                                // Ensure popover is unparented when widget is destroyed
                                let popover_weak = popover.downgrade();
                                frame_for_menu.connect_destroy(move |_| {
                                    if let Some(p) = popover_weak.upgrade() {
                                        // Defer unparent to avoid re-entrancy during widget teardown
                                        gtk4::glib::idle_add_local_once(move || {
                                            p.unparent();
                                        });
                                    }
                                });

                                // Store popover in panel state for global right-click handler
                                if let Some(state) = panel_states_end.borrow_mut().get_mut(&new_id) {
                                    state.context_popover = Some(popover);
                                }

                                // Setup drag gesture for copied panel
                                use gtk4::GestureDrag;
                                let drag_gesture_copy = GestureDrag::new();
                                drag_gesture_copy.set_button(1);

                                // Clone variables for nested closure
                                let config_for_nested = config_for_end.clone();
                                let container_for_nested = container_for_copy.clone();

                                // Store initial positions and the ID of the panel being dragged
                                let initial_positions_copy: Rc<RefCell<HashMap<String, (f64, f64)>>> =
                                    Rc::new(RefCell::new(HashMap::new()));
                                let dragged_panel_id_copy: Rc<RefCell<String>> = Rc::new(RefCell::new(String::new()));

                                // Clone for drag_begin
                                let initial_positions_begin = initial_positions_copy.clone();
                                let dragged_panel_id_begin = dragged_panel_id_copy.clone();
                                let selected_panels_drag_begin = selected_panels_end.clone();
                                let panel_states_drag_begin = panel_states_end.clone();
                                let is_dragging_drag_begin = is_dragging_end.clone();
                                let drop_zone_drag_begin = drop_zone_layer_end.clone();
                                let panel_id_drag_begin = new_id.clone();

                                drag_gesture_copy.connect_drag_begin(move |gesture, _, _| {
                                    *is_dragging_drag_begin.borrow_mut() = true;
                                    drop_zone_drag_begin.queue_draw();

                                    *dragged_panel_id_begin.borrow_mut() = panel_id_drag_begin.clone();

                                    // Check if Ctrl is held (for multi-select drag)
                                    let modifiers = gesture.current_event_state();
                                    let ctrl_pressed = modifiers.contains(gtk4::gdk::ModifierType::CONTROL_MASK);

                                    let mut selected = selected_panels_drag_begin.borrow_mut();
                                    let mut states = panel_states_drag_begin.borrow_mut();

                                    if !selected.contains(&panel_id_drag_begin) {
                                        if ctrl_pressed && !selected.is_empty() {
                                            // Ctrl is held - ADD this panel to selection
                                            selected.insert(panel_id_drag_begin.clone());
                                            if let Some(state) = states.get_mut(&panel_id_drag_begin) {
                                                state.selected = true;
                                                state.frame.add_css_class("selected");
                                            }
                                        } else {
                                            // No Ctrl - clear and select only this panel
                                            for (id, state) in states.iter_mut() {
                                                if selected.contains(id) {
                                                    state.selected = false;
                                                    state.frame.remove_css_class("selected");
                                                }
                                            }
                                            selected.clear();

                                            selected.insert(panel_id_drag_begin.clone());
                                            if let Some(state) = states.get_mut(&panel_id_drag_begin) {
                                                state.selected = true;
                                                state.frame.add_css_class("selected");
                                            }
                                        }
                                    }

                                    let mut positions = initial_positions_begin.borrow_mut();
                                    positions.clear();

                                    for id in selected.iter() {
                                        if let Some(state) = states.get(id) {
                                            if let Some(parent) = state.frame.parent() {
                                                if let Ok(fixed) = parent.downcast::<Fixed>() {
                                                    let pos = fixed.child_position(&state.frame);
                                                    positions.insert(id.clone(), pos);
                                                }
                                            }
                                        }
                                    }
                                });

                                // Clone for drag_update
                                let initial_positions_update = initial_positions_copy.clone();
                                let dragged_panel_id_update = dragged_panel_id_copy.clone();
                                let config_drag_update = config_for_end.clone();
                                let selected_panels_drag_update = selected_panels_end.clone();
                                let panel_states_drag_update = panel_states_end.clone();
                                let drag_preview_cells_drag_update = drag_preview_cells_end.clone();
                                let drop_zone_drag_update = drop_zone_layer_end.clone();

                                drag_gesture_copy.connect_drag_update(move |_, offset_x, offset_y| {
                                    let config = config_drag_update.borrow();
                                    let positions = initial_positions_update.borrow();
                                    let selected = selected_panels_drag_update.borrow();
                                    let states = panel_states_drag_update.borrow();
                                    let dragged_id = dragged_panel_id_update.borrow();

                                    let mut preview_rects = Vec::new();

                                    if let Some((dragged_orig_x, dragged_orig_y)) = positions.get(&*dragged_id) {
                                        let dragged_new_x = dragged_orig_x + offset_x;
                                        let dragged_new_y = dragged_orig_y + offset_y;

                                        let dragged_grid_x = ((dragged_new_x + config.cell_width as f64 / 2.0)
                                            / (config.cell_width + config.spacing) as f64)
                                            .floor() as i32;
                                        let dragged_grid_y = ((dragged_new_y + config.cell_height as f64 / 2.0)
                                            / (config.cell_height + config.spacing) as f64)
                                            .floor() as i32;

                                        // Use try_read to avoid blocking tokio update thread
                                        let dragged_panel_orig_grid = if let Some(state) = states.get(&*dragged_id) {
                                            state.panel.try_read()
                                                .map(|g| (g.geometry.x as i32, g.geometry.y as i32))
                                                .unwrap_or((0, 0))
                                        } else {
                                            (0, 0)
                                        };

                                        let grid_offset_x = dragged_grid_x - dragged_panel_orig_grid.0;
                                        let grid_offset_y = dragged_grid_y - dragged_panel_orig_grid.1;

                                        for id in selected.iter() {
                                            if let Some(state) = states.get(id) {
                                                // Use try_read with fallback to skip if lock unavailable
                                                if let Ok(guard) = state.panel.try_read() {
                                                    let geom = guard.geometry;
                                                    let new_grid_x = (geom.x as i32 + grid_offset_x).max(0) as u32;
                                                    let new_grid_y = (geom.y as i32 + grid_offset_y).max(0) as u32;
                                                    preview_rects.push((new_grid_x, new_grid_y, geom.width, geom.height));
                                                }
                                            }
                                        }
                                    }

                                    let mut preview_cells = drag_preview_cells_drag_update.borrow_mut();
                                    if *preview_cells != preview_rects {
                                        *preview_cells = preview_rects;
                                        drop(preview_cells);
                                        drop_zone_drag_update.queue_draw();
                                    }
                                });

                                // Clone for drag_end
                                let initial_positions_drag_end = initial_positions_copy.clone();
                                let config_drag_end = config_for_end.clone();
                                let selected_panels_drag_end = selected_panels_end.clone();
                                let panel_states_drag_end = panel_states_end.clone();
                                let occupied_cells_drag_end = occupied_cells_end.clone();
                                let drag_preview_cells_drag_end = drag_preview_cells_end.clone();
                                let is_dragging_drag_end = is_dragging_end.clone();
                                let drop_zone_drag_end = drop_zone_layer_end.clone();
                                let on_change_drag_end = on_change_end.clone();
                                let panels_drag_end = panels_for_copy.clone();
                                let app_config_drag_end = app_config_for_copy.clone();

                                drag_gesture_copy.connect_drag_end(move |gesture, offset_x, offset_y| {
                                    let config = config_drag_end.borrow();
                                    let selected = selected_panels_drag_end.borrow();
                                    let states = panel_states_drag_end.borrow();
                                    let mut occupied = occupied_cells_drag_end.borrow_mut();
                                    let positions = initial_positions_drag_end.borrow();

                                    // Check if Ctrl key is held (copy mode)
                                    let modifiers = gesture.current_event_state();
                                    let is_copy_mode = modifiers.contains(gtk4::gdk::ModifierType::CONTROL_MASK);

                                    // Phase 1: Clear occupied cells (only if moving, not copying)
                                    // Panels with ignore_collision don't participate in collision detection
                                    // Drop is a one-time user action: use blocking_read so a contended
                                    // lock can't corrupt the occupied-cells map (ghost cells).
                                    if !is_copy_mode {
                                        for id in selected.iter() {
                                            if let Some(state) = states.get(id) {
                                                let panel_guard = state.panel.blocking_read();
                                                if !panel_guard.ignore_collision {
                                                    let geom = panel_guard.geometry;
                                                    for dx in 0..geom.width {
                                                        for dy in 0..geom.height {
                                                            occupied.remove(&(geom.x + dx, geom.y + dy));
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    // Phase 2: Calculate new positions
                                    let mut new_positions: Vec<(String, u32, u32, f64, f64)> = Vec::new();
                                    let mut group_has_collision = false;

                                    for id in selected.iter() {
                                        if let Some(state) = states.get(id) {
                                            if let Some((orig_x, orig_y)) = positions.get(id) {
                                                let new_x = orig_x + offset_x;
                                                let new_y = orig_y + offset_y;

                                                let grid_x = ((new_x + config.cell_width as f64 / 2.0)
                                                    / (config.cell_width + config.spacing) as f64)
                                                    .floor()
                                                    .max(0.0) as u32;
                                                let grid_y = ((new_y + config.cell_height as f64 / 2.0)
                                                    / (config.cell_height + config.spacing) as f64)
                                                    .floor()
                                                    .max(0.0) as u32;

                                                let snapped_x = grid_x as f64 * (config.cell_width + config.spacing) as f64;
                                                let snapped_y = grid_y as f64 * (config.cell_height + config.spacing) as f64;

                                                // Check collision (skip for panels with ignore_collision)
                                                // blocking_read: skipping this check on contention would
                                                // allow silent overlaps (drop is a one-time action)
                                                {
                                                    let panel_guard = state.panel.blocking_read();
                                                    let geom = panel_guard.geometry;
                                                    if !panel_guard.ignore_collision {
                                                        for dx in 0..geom.width {
                                                            for dy in 0..geom.height {
                                                                let cell = (grid_x + dx, grid_y + dy);
                                                                if occupied.contains(&cell) {
                                                                    group_has_collision = true;
                                                                    break;
                                                                }
                                                            }
                                                            if group_has_collision {
                                                                break;
                                                            }
                                                        }
                                                    }
                                                }

                                                new_positions.push((id.clone(), grid_x, grid_y, snapped_x, snapped_y));
                                            }
                                        }
                                    }

                                    // Phase 3: Apply changes
                                    if group_has_collision && !is_copy_mode {
                                        // Restore original positions (only for panels that participate in collision)
                                        // blocking_read: failing to restore cells here would leave
                                        // ghost holes in the collision map
                                        for id in selected.iter() {
                                            if let Some(state) = states.get(id) {
                                                let panel_guard = state.panel.blocking_read();
                                                if !panel_guard.ignore_collision {
                                                    let geom = panel_guard.geometry;
                                                    for dx in 0..geom.width {
                                                        for dy in 0..geom.height {
                                                            occupied.insert((geom.x + dx, geom.y + dy));
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    } else if !group_has_collision {
                                        drop(states);
                                        drop(selected);
                                        drop(occupied);

                                        if is_copy_mode {
                                            // Copy mode - create new panels at target positions
                                            log::info!("Creating nested copies of {} panels", new_positions.len());

                                            use crate::core::Panel;

                                            for (old_id, grid_x, grid_y, _snapped_x, _snapped_y) in new_positions {
                                                // Get the source panel to copy
                                                let panel_states_read = panel_states_drag_end.borrow();
                                                if let Some(state) = panel_states_read.get(&old_id) {
                                                    let original_panel = state.panel.clone();
                                                    drop(panel_states_read);

                                                    // Read original panel configuration using blocking_read since
                                                    // copy is a one-time user action (not a hot path)
                                                    let (source_meta, displayer_id, config, background, corner_radius, border, geometry_size, scale, translate_x, translate_y, z_index, ignore_collision, panel_data) = {
                                                        let panel_guard = original_panel.blocking_read();
                                                        (
                                                            panel_guard.source.metadata().clone(),
                                                            panel_guard.displayer.id().to_string(),
                                                            panel_guard.config.clone(),
                                                            panel_guard.background.clone(),
                                                            panel_guard.corner_radius,
                                                            panel_guard.border.clone(),
                                                            (panel_guard.geometry.width, panel_guard.geometry.height),
                                                            panel_guard.scale,
                                                            panel_guard.translate_x,
                                                            panel_guard.translate_y,
                                                            panel_guard.z_index,
                                                            panel_guard.ignore_collision,
                                                            panel_guard.data.clone(),
                                                        )
                                                    };

                                                    // Generate unique ID for the new copy
                                                    let new_id = format!("panel_{}", uuid::Uuid::new_v4());

                                                    // Create new panel instance
                                                    use crate::core::PanelGeometry;
                                                    let registry = crate::core::global_registry();
                                                    if let Ok(new_source) = registry.create_source(&source_meta.id) {
                                                        if let Ok(new_displayer) = registry.create_displayer(&displayer_id) {
                                                            let geometry = PanelGeometry {
                                                                x: grid_x,
                                                                y: grid_y,
                                                                width: geometry_size.0,
                                                                height: geometry_size.1,
                                                            };

                                                            let mut new_panel = Panel::new(
                                                                new_id.clone(),
                                                                geometry,
                                                                new_source,
                                                                new_displayer,
                                                            );

                                                            // Copy all settings including scale, offset, z_index, and ignore_collision
                                                            new_panel.background = background;
                                                            new_panel.corner_radius = corner_radius;
                                                            new_panel.border = border;
                                                            new_panel.scale = scale;
                                                            new_panel.translate_x = translate_x;
                                                            new_panel.translate_y = translate_y;
                                                            new_panel.z_index = z_index;
                                                            new_panel.ignore_collision = ignore_collision;
                                                            new_panel.data = panel_data;

                                                            let new_panel = Arc::new(RwLock::new(new_panel));

                                                            // Apply configuration
                                                            {
                                                                let mut panel_guard = new_panel.blocking_write();
                                                                let _ = panel_guard.apply_config(config);
                                                            }

                                                            // Add to panels list
                                                            panels_drag_end.borrow_mut().push(new_panel.clone());

                                                            // Register with update manager so the panel gets periodic
                                                            // updates (the other copy paths do this too; omitting it
                                                            // left nested copies rendered once and frozen)
                                                            if let Some(update_manager) = crate::core::global_update_manager() {
                                                                update_manager.queue_add_panel(new_panel.clone());
                                                            }

                                                            // Mark cells as occupied (only if panel participates in collision detection)
                                                            if !ignore_collision {
                                                                let mut occupied_write = occupied_cells_drag_end.borrow_mut();
                                                                for dx in 0..geometry_size.0 {
                                                                    for dy in 0..geometry_size.1 {
                                                                        occupied_write.insert((grid_x + dx, grid_y + dy));
                                                                    }
                                                                }
                                                                drop(occupied_write);
                                                            }

                                                            // Create UI for the nested copy (similar to add_panel)
                                                            let config_read = config_for_nested.borrow();
                                                            let x = grid_x as i32 * (config_read.cell_width + config_read.spacing);
                                                            let y = grid_y as i32 * (config_read.cell_height + config_read.spacing);
                                                            let width = geometry_size.0 as i32 * config_read.cell_width
                                                                + (geometry_size.0 as i32 - 1) * config_read.spacing;
                                                            let height = geometry_size.1 as i32 * config_read.cell_height
                                                                + (geometry_size.1 as i32 - 1) * config_read.spacing;
                                                            drop(config_read);

                                                            // Create displayer widget
                                                            let widget = {
                                                                let panel_guard = new_panel.blocking_read();
                                                                panel_guard.displayer.create_widget()
                                                            };
                                                            widget.set_size_request(width, height);

                                                            // For clock displayers, add click handler for alarm/timer management
                                                            attach_clock_click_handler(&widget, &new_panel, &displayer_id);

                                                            // Create background drawing area
                                                            use gtk4::DrawingArea;
                                                            let background_area = DrawingArea::new();
                                                            background_area.set_size_request(width, height);

                                                            // Setup background rendering
                                                            let panel_clone_bg = new_panel.clone();
                                                            let app_config_bg = app_config_drag_end.clone();
                                                            let background_area_weak = background_area.downgrade();
                                                            background_area.set_draw_func(move |_, cr, w, h| {
                                                                match panel_clone_bg.try_read() {
                                                                    Ok(panel_guard) => {
                                                                        let width = w as f64;
                                                                        let height = h as f64;
                                                                        let radius = panel_guard.corner_radius.min(width / 2.0).min(height / 2.0);

                                                                        cr.new_path();
                                                                        if radius > 0.0 {
                                                                            cr.arc(radius, radius, radius, std::f64::consts::PI, 3.0 * std::f64::consts::PI / 2.0);
                                                                            cr.arc(width - radius, radius, radius, 3.0 * std::f64::consts::PI / 2.0, 0.0);
                                                                            cr.arc(width - radius, height - radius, radius, 0.0, std::f64::consts::PI / 2.0);
                                                                            cr.arc(radius, height - radius, radius, std::f64::consts::PI / 2.0, std::f64::consts::PI);
                                                                            cr.close_path();
                                                                        } else {
                                                                            cr.rectangle(0.0, 0.0, width, height);
                                                                        }

                                                                        cr.save().ok();
                                                                        cr.clip();
                                                                        let source_values = panel_guard.source.get_values();
                                                                        let theme = app_config_bg
                        .borrow()
                        .resolve_theme_for(&panel_guard.theme_ref(), panel_guard.group_id());
                                                                        if let Err(e) = crate::ui::render_background_with_source_and_theme(cr, &panel_guard.background, width, height, &source_values, Some(&theme)) {
                                                                            log::warn!("Failed to render background: {}", e);
                                                                        }
                                                                        cr.restore().ok();

                                                                        if panel_guard.border.enabled {
                                                                            if radius > 0.0 {
                                                                                cr.arc(radius, radius, radius, std::f64::consts::PI, 3.0 * std::f64::consts::PI / 2.0);
                                                                                cr.arc(width - radius, radius, radius, 3.0 * std::f64::consts::PI / 2.0, 0.0);
                                                                                cr.arc(width - radius, height - radius, radius, 0.0, std::f64::consts::PI / 2.0);
                                                                                cr.arc(radius, height - radius, radius, std::f64::consts::PI / 2.0, std::f64::consts::PI);
                                                                                cr.close_path();
                                                                            } else {
                                                                                cr.rectangle(0.0, 0.0, width, height);
                                                                            }
                                                                            panel_guard.border.color.apply_to_cairo(cr);
                                                                            cr.set_line_width(panel_guard.border.width);
                                                                            cr.stroke().ok();
                                                                        }
                                                                    }
                                                                    Err(_) => {
                                                                        // Lock contention - schedule a retry on next frame
                                                                        log::debug!("Skipped background render due to lock contention, scheduling retry");
                                                                        if let Some(bg_area) = background_area_weak.upgrade() {
                                                                            gtk4::glib::idle_add_local_once(move || {
                                                                                bg_area.queue_draw();
                                                                            });
                                                                        }
                                                                    }
                                                                }
                                                            });

                                                            // Create overlay
                                                            use gtk4::Overlay;
                                                            let overlay = Overlay::new();
                                                            overlay.set_child(Some(&background_area));
                                                            widget.add_css_class("transparent-background");
                                                            overlay.add_overlay(&widget);

                                                            // Create frame
                                                            use gtk4::Frame;
                                                            let frame = Frame::new(None);
                                                            frame.set_child(Some(&overlay));
                                                            frame.set_size_request(width, height);

                                                            // Widget-level corner-radius clip + indicator background timer
                                                            apply_corner_radius_css(&frame, &new_id, corner_radius);
                                                            ensure_indicator_background_timer(&new_panel, &background_area);

                                                            // Store panel state (context_popover added by deferred setup)
                                                            panel_states_drag_end.borrow_mut().insert(
                                                                new_id.clone(),
                                                                PanelState {
                                                                    widget: widget.clone(),
                                                                    frame: frame.clone(),
                                                                    panel: new_panel.clone(),
                                                                    selected: false,
                                                                    background_area: background_area.clone(),
                                                                    context_popover: None,
                                                                },
                                                            );

                                                            // Setup interaction for nested copy
                                                            // Use idle_add to defer setup until after current borrow is released
                                                            let widget_for_interaction = widget.clone();
                                                            let frame_for_interaction = frame.clone();
                                                            let new_panel_for_interaction = new_panel.clone();
                                                            let new_id_for_interaction = new_id.clone();
                                                            let panel_states_for_interaction = panel_states_drag_end.clone();
                                                            let selected_panels_for_interaction = selected_panels_drag_end.clone();
                                                            let occupied_cells_for_interaction = occupied_cells_drag_end.clone();
                                                            let config_for_interaction = config_for_nested.clone();
                                                            let container_for_interaction = container_for_nested.clone();
                                                            let on_change_for_interaction = on_change_drag_end.clone();
                                                            let drop_zone_for_interaction = drop_zone_drag_end.clone();
                                                            let panels_for_interaction = panels_drag_end.clone();
                                                            let is_dragging_for_interaction = is_dragging_drag_end.clone();
                                                            let drag_preview_cells_for_interaction = drag_preview_cells_drag_end.clone();
                                                            let app_config_for_interaction = app_config_drag_end.clone();

                                                            gtk4::glib::idle_add_local_once(move || {
                                                                setup_copied_panel_interaction(
                                                                    &widget_for_interaction,
                                                                    &frame_for_interaction,
                                                                    new_panel_for_interaction,
                                                                    new_id_for_interaction,
                                                                    panel_states_for_interaction,
                                                                    selected_panels_for_interaction,
                                                                    occupied_cells_for_interaction,
                                                                    config_for_interaction,
                                                                    container_for_interaction,
                                                                    on_change_for_interaction,
                                                                    drop_zone_for_interaction,
                                                                    panels_for_interaction,
                                                                    is_dragging_for_interaction,
                                                                    drag_preview_cells_for_interaction,
                                                                    app_config_for_interaction,
                                                                );
                                                            });

                                                            // Add to container
                                                            container_for_nested.put(&frame, x as f64, y as f64);

                                                            // Update the panel with initial data using try_write (should always succeed for new panel)
                                                            if let Ok(mut panel_guard) = new_panel.try_write() {
                                                                let _ = panel_guard.update();
                                                            }

                                                            log::info!("Created and displayed nested copy panel: {} at ({}, {})", new_id, grid_x, grid_y);
                                                        }
                                                    }
                                                }
                                            }

                                            // Trigger change callback
                                            if let Some(ref callback) = *on_change_drag_end.borrow() {
                                                callback();
                                            }
                                        } else {
                                            // Move mode
                                            let _selected = selected_panels_drag_end.borrow();
                                            let states = panel_states_drag_end.borrow();
                                            let mut occupied = occupied_cells_drag_end.borrow_mut();

                                            for (id, grid_x, grid_y, snapped_x, snapped_y) in new_positions {
                                                if let Some(state) = states.get(&id) {
                                                    if let Some(parent) = state.frame.parent() {
                                                        if let Ok(fixed) = parent.downcast::<Fixed>() {
                                                            fixed.move_(&state.frame, snapped_x, snapped_y);
                                                        }
                                                    }

                                                    // Update geometry and mark cells using blocking_write:
                                                    // drop is a one-time user action, and a contended lock
                                                    // previously deferred the geometry write (or skipped the
                                                    // occupied-cell marking), corrupting the collision map
                                                    let mut panel_guard = state.panel.blocking_write();
                                                    panel_guard.geometry.x = grid_x;
                                                    panel_guard.geometry.y = grid_y;
                                                    let ignore_collision = panel_guard.ignore_collision;
                                                    let geom = panel_guard.geometry;
                                                    drop(panel_guard);

                                                    // Mark new cells as occupied (only if panel participates in collision)
                                                    if !ignore_collision {
                                                        for dx in 0..geom.width {
                                                            for dy in 0..geom.height {
                                                                occupied.insert((grid_x + dx, grid_y + dy));
                                                            }
                                                        }
                                                    }
                                                }
                                            }

                                            if let Some(ref callback) = *on_change_drag_end.borrow() {
                                                callback();
                                            }
                                        }
                                    }

                                    // Clear preview and disable grid
                                    *drag_preview_cells_drag_end.borrow_mut() = Vec::new();
                                    *is_dragging_drag_end.borrow_mut() = false;
                                    drop_zone_drag_end.queue_draw();
                                });

                                frame.add_controller(drag_gesture_copy);

                                // Add to container
                                container_for_copy.put(&frame, x as f64, y as f64);

                                // Update the panel to populate the displayer with data using try_write (should always succeed for new panel)
                                if let Ok(mut panel_guard) = new_panel.try_write() {
                                    let _ = panel_guard.update();
                                }

                                log::info!("Created panel copy: {} at ({}, {})", new_id, grid_x, grid_y);
                            }
                        }
                    }
                }
            } else {
                // MOVE MODE: Move ALL panels to new positions
                for (id, grid_x, grid_y, snapped_x, snapped_y) in new_positions {
                    if let Some(state) = states.get(&id) {
                        // Move widget
                        if let Some(parent) = state.frame.parent() {
                            if let Ok(fixed) = parent.downcast::<Fixed>() {
                                fixed.move_(&state.frame, snapped_x, snapped_y);
                            }
                        }

                        // Update geometry and mark cells using blocking_write: drop is a
                        // one-time user action, and a contended lock previously deferred
                        // the geometry write (or skipped the occupied-cell marking),
                        // corrupting the collision map
                        let mut panel_guard = state.panel.blocking_write();
                        panel_guard.geometry.x = grid_x;
                        panel_guard.geometry.y = grid_y;
                        let ignore_collision = panel_guard.ignore_collision;
                        let geom = panel_guard.geometry;
                        drop(panel_guard);

                        // Mark new cells as occupied (only if panel participates in collision)
                        if !ignore_collision {
                            for dx in 0..geom.width {
                                for dy in 0..geom.height {
                                    occupied.insert((grid_x + dx, grid_y + dy));
                                }
                            }
                        }
                    }
                }
            }

            // Update container size to fit all content (for scrolling)
            {
                let config = config_for_end.borrow();
                let states = panel_states_end.borrow();
                let cell_width = config.cell_width;
                let cell_height = config.cell_height;
                let spacing = config.spacing;

                let mut max_width = config.columns as i32 * (cell_width + spacing) - spacing;
                let mut max_height = config.rows as i32 * (cell_height + spacing) - spacing;

                for (_panel_id, state) in states.iter() {
                    // Use try_read to avoid blocking tokio update thread
                    if let Ok(panel_guard) = state.panel.try_read() {
                        let geom = &panel_guard.geometry;
                        let panel_right = (geom.x + geom.width) as i32 * (cell_width + spacing) - spacing;
                        let panel_bottom = (geom.y + geom.height) as i32 * (cell_height + spacing) - spacing;
                        max_width = max_width.max(panel_right);
                        max_height = max_height.max(panel_bottom);
                    }
                }

                container_for_copy.set_size_request(max_width, max_height);
                drop_zone_layer_end.set_size_request(max_width, max_height);
            }

            // Notify that panel positions have changed
            if let Some(callback) = on_change_end.borrow().as_ref() {
                callback();
            }

            // Disable grid visualization
            *is_dragging_end.borrow_mut() = false;

            // Clear drop preview
            drag_preview_cells_end.borrow_mut().clear();
            drop_zone_layer_end.queue_draw();
        });

        frame.add_controller(drag_gesture);
    }

    /// Remove a panel by ID
    pub fn remove_panel(&mut self, panel_id: &str) -> Option<Arc<RwLock<Panel>>> {
        // Find position first, then release borrow before mutating.
        // Delete is a one-time user action: blocking_read so a contended lock
        // can't make a panel silently survive its own deletion.
        let pos = self
            .panels
            .borrow()
            .iter()
            .position(|p| p.blocking_read().id == panel_id);

        if let Some(pos) = pos {
            let panel = self.panels.borrow_mut().remove(pos);

            // Unregister from update manager to stop updates
            if let Some(update_manager) = crate::core::global_update_manager() {
                update_manager.queue_remove_panel(panel_id.to_string());
            }

            // Remove from states and container
            if let Some(state) = self.panel_states.borrow_mut().remove(panel_id) {
                // Unparent popover BEFORE removing frame to avoid GTK finalization crash
                if let Some(popover) = &state.context_popover {
                    popover.unparent();
                }

                // Clean up event controllers and action groups to prevent memory leaks
                cleanup_widget_controllers(&state.widget);
                cleanup_widget_controllers(&state.frame);
                cleanup_widget_controllers(&state.background_area);

                self.container.remove(&state.frame);

                // Drop the panel's corner-radius CSS provider
                remove_corner_radius_css(panel_id);

                // Clear occupied cells (only if panel participated in collision detection)
                // blocking_read: a contended lock here previously left ghost cells behind
                let panel_guard = state.panel.blocking_read();
                if !panel_guard.ignore_collision {
                    let geom = panel_guard.geometry;
                    drop(panel_guard); // Release lock before borrowing occupied_cells
                    let mut occupied = self.occupied_cells.borrow_mut();
                    for dx in 0..geom.width {
                        for dy in 0..geom.height {
                            occupied.remove(&(geom.x + dx, geom.y + dy));
                        }
                    }
                }
            }

            // Remove from selection
            self.selected_panels.borrow_mut().remove(panel_id);

            Some(panel)
        } else {
            None
        }
    }

    /// Remove all panels from the grid
    pub fn clear_all_panels(&mut self) {
        // One-time action: blocking_read so no panel is silently skipped
        let panel_ids: Vec<String> = self
            .panels
            .borrow()
            .iter()
            .map(|p| p.blocking_read().id.clone())
            .collect();

        // Remove each panel
        for panel_id in panel_ids {
            self.remove_panel(&panel_id);
        }
    }

    pub fn widget(&self) -> Widget {
        self.overlay.clone().upcast()
    }

    /// Get the current content size (width, height) in pixels
    /// This accounts for panels that may extend beyond the default grid bounds
    pub fn get_content_size(&self) -> (i32, i32) {
        let config = self.config.borrow();
        let cell_width = config.cell_width;
        let cell_height = config.cell_height;
        let spacing = config.spacing;

        // Start with config-based size
        let mut max_width = config.columns as i32 * (cell_width + spacing) - spacing;
        let mut max_height = config.rows as i32 * (cell_height + spacing) - spacing;

        // Check if any panels extend beyond the default grid bounds
        for (_panel_id, state) in self.panel_states.borrow().iter() {
            // Use try_read to avoid blocking tokio update thread
            if let Ok(panel_guard) = state.panel.try_read() {
                let geom = &panel_guard.geometry;

                // Calculate pixel position + size for this panel
                let panel_right = (geom.x + geom.width) as i32 * (cell_width + spacing) - spacing;
                let panel_bottom =
                    (geom.y + geom.height) as i32 * (cell_height + spacing) - spacing;

                max_width = max_width.max(panel_right);
                max_height = max_height.max(panel_bottom);
            }
        }

        (max_width, max_height)
    }

    /// Update the container size to fit all content
    /// Call this after adding/moving panels to ensure scrolling works correctly
    pub fn update_content_bounds(&self) {
        let (width, height) = self.get_content_size();
        self.container.set_size_request(width, height);
        self.drop_zone_layer.set_size_request(width, height);
    }

    /// Set the viewport (window) dimensions for auto-scroll boundary visualization
    /// These rectangles are shown when dragging panels to help with placement
    pub fn set_viewport_size(&self, width: i32, height: i32) {
        *self.viewport_size.borrow_mut() = (width, height);
        // Trigger redraw of drop zone layer to update viewport boundaries
        self.drop_zone_layer.queue_draw();
    }

    /// Trigger redraw of all panels (useful when global theme changes)
    pub fn queue_redraw_all_panels(&self) {
        let states = self.panel_states.borrow();
        for state in states.values() {
            state.background_area.queue_draw();
            state.widget.queue_draw();
        }
    }

    /// Show or hide the grid overlay (cell grid and viewport boundaries)
    /// Used for space bar hold and window resize visualization
    pub fn set_grid_visible(&self, visible: bool) {
        *self.is_dragging.borrow_mut() = visible;
        self.drop_zone_layer.queue_draw();
    }

    /// Update grid cell size and spacing
    pub fn update_grid_size(&mut self, cell_width: i32, cell_height: i32, spacing: i32) {
        // Update config values
        {
            let mut config = self.config.borrow_mut();
            config.cell_width = cell_width;
            config.cell_height = cell_height;
            config.spacing = spacing;
        }

        // Update container size
        let config = self.config.borrow();
        let width = config.columns as i32 * (cell_width + spacing) - spacing;
        let height = config.rows as i32 * (cell_height + spacing) - spacing;
        drop(config);
        self.container.set_size_request(width, height);
        self.drop_zone_layer.set_size_request(width, height);

        // Update all panel sizes and positions
        // Use try_read to avoid deadlock with update manager
        for (_panel_id, state) in self.panel_states.borrow_mut().iter_mut() {
            let panel_guard = match state.panel.try_read() {
                Ok(guard) => guard,
                Err(_) => {
                    // Panel is locked by update manager, skip - it will update on next redraw
                    log::debug!("Skipping panel resize, lock held by update manager");
                    continue;
                }
            };
            let geom = &panel_guard.geometry;

            // Calculate new pixel dimensions
            let pixel_width = geom.width as i32 * cell_width + (geom.width as i32 - 1) * spacing;
            let pixel_height =
                geom.height as i32 * cell_height + (geom.height as i32 - 1) * spacing;
            let x = (geom.x as i32 * (cell_width + spacing)) as f64;
            let y = (geom.y as i32 * (cell_height + spacing)) as f64;

            // Update frame size and position
            state.frame.set_size_request(pixel_width, pixel_height);
            self.container.move_(&state.frame, x, y);

            // Update widget size
            state.widget.set_size_request(pixel_width, pixel_height);

            // Update background area size
            state
                .background_area
                .set_size_request(pixel_width, pixel_height);
        }

        self.drop_zone_layer.queue_draw();
    }

    pub fn set_config(&mut self, new_config: GridConfig) {
        *self.config.borrow_mut() = new_config;
        let width = new_config.columns as i32 * (new_config.cell_width + new_config.spacing)
            - new_config.spacing;
        let height = new_config.rows as i32 * (new_config.cell_height + new_config.spacing)
            - new_config.spacing;
        self.container.set_size_request(width, height);
        self.drop_zone_layer.set_size_request(width, height);
    }

    pub fn config(&self) -> GridConfig {
        *self.config.borrow()
    }

    /// Clean up all panels and their event controllers to allow clean exit.
    /// This should be called before the window is destroyed.
    pub fn cleanup(&self) {
        log::info!("GridLayout cleanup: removing all panel controllers");

        // Clean up all panel widgets
        let states = self.panel_states.borrow();
        for (panel_id, state) in states.iter() {
            log::debug!("Cleaning up panel: {}", panel_id);
            cleanup_widget_controllers(&state.widget);
            cleanup_widget_controllers(&state.frame);
            cleanup_widget_controllers(&state.background_area);
        }
        drop(states);

        // Clean up the container's controllers
        cleanup_widget_controllers(&self.container);
        cleanup_widget_controllers(&self.overlay);

        // Clear all panel states to drop references
        self.panel_states.borrow_mut().clear();
        self.panels.borrow_mut().clear();
        self.selected_panels.borrow_mut().clear();
        self.occupied_cells.borrow_mut().clear();

        log::info!("GridLayout cleanup complete");
    }
}

/// Helper function to setup interaction for a copied panel
/// This is called via idle_add to avoid borrow conflicts during copy operations
#[allow(clippy::too_many_arguments)]
fn setup_copied_panel_interaction(
    widget: &Widget,
    frame: &Frame,
    panel: Arc<RwLock<Panel>>,
    panel_id: String,
    panel_states: Rc<RefCell<HashMap<String, PanelState>>>,
    selected_panels: Rc<RefCell<HashSet<String>>>,
    occupied_cells: Rc<RefCell<HashSet<(u32, u32)>>>,
    config: Rc<RefCell<GridConfig>>,
    container: Fixed,
    on_change: Rc<RefCell<Option<Box<dyn Fn()>>>>,
    drop_zone_layer: DrawingArea,
    panels: Rc<RefCell<Vec<Arc<RwLock<Panel>>>>>,
    is_dragging: Rc<RefCell<bool>>,
    drag_preview_cells: Rc<RefCell<Vec<(u32, u32, u32, u32)>>>,
    app_config: Rc<RefCell<crate::config::AppConfig>>,
) {
    use gtk4::gio;

    // Setup click selection gesture
    let gesture_click = GestureClick::new();
    let panel_states_click = panel_states.clone();
    let selected_panels_click = selected_panels.clone();
    let panel_id_click = panel_id.clone();
    let frame_click = frame.clone();

    gesture_click.connect_pressed(move |gesture, _, _, _| {
        use gtk4::gdk::ModifierType;
        let modifiers = gesture.current_event_state();
        let ctrl_pressed = modifiers.contains(ModifierType::CONTROL_MASK);

        let mut states = panel_states_click.borrow_mut();
        let mut selected = selected_panels_click.borrow_mut();

        if ctrl_pressed {
            if selected.contains(&panel_id_click) {
                selected.remove(&panel_id_click);
                if let Some(state) = states.get_mut(&panel_id_click) {
                    state.selected = false;
                    frame_click.remove_css_class("selected");
                }
            } else {
                selected.insert(panel_id_click.clone());
                if let Some(state) = states.get_mut(&panel_id_click) {
                    state.selected = true;
                    frame_click.add_css_class("selected");
                }
            }
        } else if !selected.contains(&panel_id_click) || selected.len() == 1 {
            for (id, state) in states.iter_mut() {
                if state.selected && id != &panel_id_click {
                    state.selected = false;
                    state.frame.remove_css_class("selected");
                }
            }
            selected.clear();
            selected.insert(panel_id_click.clone());
            if let Some(state) = states.get_mut(&panel_id_click) {
                state.selected = true;
                frame_click.add_css_class("selected");
            }
        }
    });
    widget.add_controller(gesture_click);

    // Setup action group
    let action_group = gio::SimpleActionGroup::new();

    // Properties dialog
    let tree_action = gio::SimpleAction::new("properties", None);
    let panel_tree = panel.clone();
    let anchor_tree = widget.clone();
    tree_action.connect_activate(move |_, _| {
        crate::ui::config_tree::open_tree_properties(&panel_tree, &anchor_tree);
    });
    action_group.add_action(&tree_action);

    // Delete action
    let delete_action = gio::SimpleAction::new("delete", None);
    let panel_id_del = panel_id.clone();
    let selected_panels_del = selected_panels.clone();
    let panel_states_del = panel_states.clone();
    let occupied_cells_del = occupied_cells.clone();
    let panels_del = panels.clone();
    let on_change_del = on_change.clone();
    let container_del = container.clone();

    delete_action.connect_activate(move |_, _| {
        use gtk4::AlertDialog;

        let selected = selected_panels_del.borrow();
        let panel_ids: Vec<String> = if selected.is_empty() || !selected.contains(&panel_id_del) {
            vec![panel_id_del.clone()]
        } else {
            selected.iter().cloned().collect()
        };
        let count = panel_ids.len();
        drop(selected);

        let dialog = AlertDialog::builder()
            .message(format!(
                "Delete {} Panel{}?",
                count,
                if count > 1 { "s" } else { "" }
            ))
            .detail(format!(
                "This will permanently delete the selected panel{}.",
                if count > 1 { "s" } else { "" }
            ))
            .modal(true)
            .buttons(vec!["Cancel", "Delete"])
            .default_button(0)
            .cancel_button(0)
            .build();

        let selected_panels_confirm = selected_panels_del.clone();
        let panel_states_confirm = panel_states_del.clone();
        let occupied_cells_confirm = occupied_cells_del.clone();
        let panels_confirm = panels_del.clone();
        let on_change_confirm = on_change_del.clone();
        let container_confirm = container_del.clone();

        if let Some(root) = container_del.root() {
            if let Some(window) = root.downcast_ref::<gtk4::Window>() {
                dialog.choose(
                    Some(window),
                    gtk4::gio::Cancellable::NONE,
                    move |response| {
                        if let Ok(1) = response {
                            delete_selected_panels(
                                &panel_ids,
                                &selected_panels_confirm,
                                &panel_states_confirm,
                                &occupied_cells_confirm,
                                &container_confirm,
                                &panels_confirm,
                                &on_change_confirm,
                            );
                        }
                    },
                );
            }
        }
    });
    action_group.add_action(&delete_action);

    // Copy Style action
    let copy_style_action = gio::SimpleAction::new("copy_style", None);
    let panel_copy_style = panel.clone();
    copy_style_action.connect_activate(move |_, _| {
        log::info!("Copying panel style");
        let panel_guard = panel_copy_style.blocking_read();
        use crate::ui::{PanelStyle, CLIPBOARD};

        let mut displayer_config = panel_guard.config.clone();
        filter_source_config_keys(&mut displayer_config);

        let style = PanelStyle {
            background: panel_guard.background.clone(),
            corner_radius: panel_guard.corner_radius,
            border: panel_guard.border.clone(),
            displayer_config,
        };

        if let Ok(mut clipboard) = CLIPBOARD.lock() {
            clipboard.copy_panel_style(style);
        }
    });
    action_group.add_action(&copy_style_action);

    // Paste Style action
    let paste_style_action = gio::SimpleAction::new("paste_style", None);
    let panel_paste_style = panel.clone();
    let panel_states_paste = panel_states.clone();
    let on_change_paste = on_change.clone();
    let drop_zone_paste = drop_zone_layer.clone();
    paste_style_action.connect_activate(move |_, _| {
        use crate::ui::CLIPBOARD;

        if let Ok(clipboard) = CLIPBOARD.lock() {
            if let Some(style) = clipboard.paste_panel_style() {
                let panel_id = {
                    let mut panel_guard = panel_paste_style.blocking_write();
                    panel_guard.background = style.background;
                    panel_guard.corner_radius = style.corner_radius;
                    panel_guard.border = style.border;

                    for (key, value) in style.displayer_config {
                        panel_guard.config.insert(key, value);
                    }

                    let config_clone = panel_guard.config.clone();
                    let _ = panel_guard.displayer.apply_config(&config_clone);
                    panel_guard.id.clone()
                };

                if let Some(state) = panel_states_paste.borrow().get(&panel_id) {
                    state.background_area.queue_draw();
                    state.widget.queue_draw();
                }

                if let Some(ref callback) = *on_change_paste.borrow() {
                    callback();
                }
                drop_zone_paste.queue_draw();
            }
        }
    });
    action_group.add_action(&paste_style_action);

    // Set as Default Style action
    let set_default_style_action = gio::SimpleAction::new("set_default_style", None);
    let panel_set_default = panel.clone();
    set_default_style_action.connect_activate(move |_, _| {
        use crate::config::DefaultsConfig;

        log::info!("Setting panel style as default");
        let panel_guard = panel_set_default.blocking_read();

        let displayer_id = panel_guard.displayer.id().to_string();

        // Use to_inner_value() to save just the config, not the enum wrapper
        let displayer_config = if let Some(typed_config) = panel_guard.displayer.get_typed_config()
        {
            typed_config.to_inner_value()
        } else {
            let mut config = panel_guard.config.clone();
            filter_source_config_keys(&mut config);
            serde_json::to_value(&config).ok()
        };

        drop(panel_guard);

        if let Some(config_value) = displayer_config {
            let mut defaults = DefaultsConfig::load();
            defaults.set_displayer_default(&displayer_id, config_value);
            if let Err(e) = defaults.save() {
                log::warn!("Failed to save default style: {}", e);
            }
        }
    });
    action_group.add_action(&set_default_style_action);

    // Save to File action
    let save_to_file_action = gio::SimpleAction::new("save_to_file", None);
    let panel_save_file = panel.clone();
    let container_for_save = container.clone();
    save_to_file_action.connect_activate(move |_, _| {
        let panel_data = {
            let panel_guard = panel_save_file.blocking_read();
            panel_guard.to_data()
        };

        if let Some(root) = container_for_save.root() {
            if let Some(window) = root.downcast_ref::<gtk4::Window>() {
                let window_clone = window.clone();
                let data = panel_data;

                gtk4::glib::MainContext::default().spawn_local(async move {
                    use gtk4::FileDialog;

                    let initial_dir =
                        directories::ProjectDirs::from("com", "github.hilgardt_collab", "rg-sens")
                            .map(|d| d.config_dir().to_path_buf())
                            .unwrap_or_else(|| std::path::PathBuf::from("/"));

                    let json_filter = gtk4::FileFilter::new();
                    json_filter.set_name(Some("JSON files"));
                    json_filter.add_pattern("*.json");

                    let filters = gio::ListStore::new::<gtk4::FileFilter>();
                    filters.append(&json_filter);

                    let suggested_name = format!("panel_{}.json", data.id.replace('-', "_"));

                    let file_dialog = FileDialog::builder()
                        .title("Save Panel to File")
                        .modal(true)
                        .initial_folder(&gio::File::for_path(&initial_dir))
                        .initial_name(&suggested_name)
                        .filters(&filters)
                        .default_filter(&json_filter)
                        .build();

                    if let Ok(file) = file_dialog.save_future(Some(&window_clone)).await {
                        if let Some(path) = file.path() {
                            if let Ok(json) = serde_json::to_string_pretty(&data) {
                                let _ = std::fs::write(&path, json);
                            }
                        }
                    }
                });
            }
        }
    });
    action_group.add_action(&save_to_file_action);

    frame.insert_action_group("panel", Some(&action_group));

    // Setup context menu popover (no per-panel gesture - global handler shows it)
    let menu = create_panel_context_menu();
    let popover = PopoverMenu::from_model(Some(&menu));
    popover.set_parent(frame);
    popover.set_has_arrow(false);
    add_next_theme_action(&action_group, &popover, &panel);

    // Ensure popover is unparented when widget is destroyed
    let popover_weak = popover.downgrade();
    widget.connect_destroy(move |_| {
        if let Some(p) = popover_weak.upgrade() {
            // Defer unparent to avoid re-entrancy during widget teardown
            gtk4::glib::idle_add_local_once(move || {
                p.unparent();
            });
        }
    });

    // Store popover in panel state for global right-click handler
    if let Some(state) = panel_states.borrow_mut().get_mut(&panel_id) {
        state.context_popover = Some(popover);
    }

    // Setup drag gesture
    let drag_gesture = GestureDrag::new();
    drag_gesture.set_button(1);

    let initial_positions: Rc<RefCell<HashMap<String, (f64, f64)>>> =
        Rc::new(RefCell::new(HashMap::new()));
    let dragged_panel_id: Rc<RefCell<String>> = Rc::new(RefCell::new(String::new()));

    // drag_begin
    let initial_positions_begin = initial_positions.clone();
    let dragged_panel_id_begin = dragged_panel_id.clone();
    let selected_panels_begin = selected_panels.clone();
    let panel_states_begin = panel_states.clone();
    let is_dragging_begin = is_dragging.clone();
    let drop_zone_begin = drop_zone_layer.clone();
    let panel_id_begin = panel_id.clone();
    let frame_begin = frame.clone();

    drag_gesture.connect_drag_begin(move |gesture, _, _| {
        *is_dragging_begin.borrow_mut() = true;
        drop_zone_begin.queue_draw();
        *dragged_panel_id_begin.borrow_mut() = panel_id_begin.clone();

        let modifiers = gesture.current_event_state();
        let ctrl_pressed = modifiers.contains(gtk4::gdk::ModifierType::CONTROL_MASK);

        let mut selected = selected_panels_begin.borrow_mut();
        let mut states = panel_states_begin.borrow_mut();

        if !selected.contains(&panel_id_begin) {
            if ctrl_pressed && !selected.is_empty() {
                selected.insert(panel_id_begin.clone());
                if let Some(state) = states.get_mut(&panel_id_begin) {
                    state.selected = true;
                    state.frame.add_css_class("selected");
                }
            } else {
                for (id, state) in states.iter_mut() {
                    if selected.contains(id) {
                        state.selected = false;
                        state.frame.remove_css_class("selected");
                    }
                }
                selected.clear();
                selected.insert(panel_id_begin.clone());
                if let Some(state) = states.get_mut(&panel_id_begin) {
                    state.selected = true;
                    frame_begin.add_css_class("selected");
                }
            }
        }

        let mut positions = initial_positions_begin.borrow_mut();
        positions.clear();

        for id in selected.iter() {
            if let Some(state) = states.get(id) {
                if let Some(parent) = state.frame.parent() {
                    if let Ok(fixed) = parent.downcast::<Fixed>() {
                        let pos = fixed.child_position(&state.frame);
                        positions.insert(id.clone(), pos);
                    }
                }
            }
        }
    });

    // drag_update
    let initial_positions_update = initial_positions.clone();
    let dragged_panel_id_update = dragged_panel_id.clone();
    let config_update = config.clone();
    let selected_panels_update = selected_panels.clone();
    let panel_states_update = panel_states.clone();
    let drag_preview_cells_update = drag_preview_cells.clone();
    let drop_zone_update = drop_zone_layer.clone();

    drag_gesture.connect_drag_update(move |_, offset_x, offset_y| {
        let cfg = config_update.borrow();
        let positions = initial_positions_update.borrow();
        let selected = selected_panels_update.borrow();
        let states = panel_states_update.borrow();
        let dragged_id = dragged_panel_id_update.borrow();

        let mut preview_rects = Vec::new();

        if let Some((dragged_orig_x, dragged_orig_y)) = positions.get(&*dragged_id) {
            let dragged_new_x = dragged_orig_x + offset_x;
            let dragged_new_y = dragged_orig_y + offset_y;

            let dragged_grid_x = ((dragged_new_x + cfg.cell_width as f64 / 2.0)
                / (cfg.cell_width + cfg.spacing) as f64)
                .floor()
                .max(0.0) as u32;
            let dragged_grid_y = ((dragged_new_y + cfg.cell_height as f64 / 2.0)
                / (cfg.cell_height + cfg.spacing) as f64)
                .floor()
                .max(0.0) as u32;

            if let Some(dragged_state) = states.get(&*dragged_id) {
                // Use try_read to avoid blocking tokio update thread
                if let Ok(dragged_guard) = dragged_state.panel.try_read() {
                    let dragged_geom = dragged_guard.geometry;
                    drop(dragged_guard);

                    let delta_grid_x = dragged_grid_x as i32 - dragged_geom.x as i32;
                    let delta_grid_y = dragged_grid_y as i32 - dragged_geom.y as i32;

                    for id in selected.iter() {
                        if let Some(state) = states.get(id) {
                            // Use try_read with fallback to skip if lock unavailable
                            if let Ok(guard) = state.panel.try_read() {
                                let geom = guard.geometry;
                                let new_grid_x = (geom.x as i32 + delta_grid_x).max(0) as u32;
                                let new_grid_y = (geom.y as i32 + delta_grid_y).max(0) as u32;
                                preview_rects.push((
                                    new_grid_x,
                                    new_grid_y,
                                    geom.width,
                                    geom.height,
                                ));
                            }
                        }
                    }
                }
            }
        }

        let mut preview_cells = drag_preview_cells_update.borrow_mut();
        if *preview_cells != preview_rects {
            *preview_cells = preview_rects;
            drop(preview_cells);
            drop_zone_update.queue_draw();
        }
    });

    // drag_end
    let initial_positions_end = initial_positions.clone();
    let dragged_panel_id_end = dragged_panel_id.clone();
    let config_end = config.clone();
    let selected_panels_end = selected_panels.clone();
    let panel_states_end = panel_states.clone();
    let occupied_cells_end = occupied_cells.clone();
    let drag_preview_cells_end = drag_preview_cells.clone();
    let is_dragging_end = is_dragging.clone();
    let drop_zone_end = drop_zone_layer.clone();
    let on_change_end = on_change.clone();
    let container_end = container.clone();
    let panels_end = panels.clone();
    let app_config_end = app_config.clone();

    drag_gesture.connect_drag_end(move |gesture, offset_x, offset_y| {
        let cfg = config_end.borrow();
        let selected = selected_panels_end.borrow();
        let states = panel_states_end.borrow();
        let mut occupied = occupied_cells_end.borrow_mut();
        let positions = initial_positions_end.borrow();
        let dragged_id = dragged_panel_id_end.borrow();

        let modifiers = gesture.current_event_state();
        let is_copy_mode = modifiers.contains(gtk4::gdk::ModifierType::CONTROL_MASK);

        // Clear occupied cells only if moving (skip panels with ignore_collision)
        // Drop is a one-time user action: blocking_read so a contended lock
        // can't corrupt the occupied-cells map
        if !is_copy_mode {
            for id in selected.iter() {
                if let Some(state) = states.get(id) {
                    let panel_guard = state.panel.blocking_read();
                    if !panel_guard.ignore_collision {
                        let geom = panel_guard.geometry;
                        for dx in 0..geom.width {
                            for dy in 0..geom.height {
                                occupied.remove(&(geom.x + dx, geom.y + dy));
                            }
                        }
                    }
                }
            }
        }

        // Calculate new positions
        let mut new_positions: Vec<(String, u32, u32, f64, f64)> = Vec::new();
        let mut group_has_collision = false;

        if let Some((dragged_orig_x, dragged_orig_y)) = positions.get(&*dragged_id) {
            let dragged_new_x = dragged_orig_x + offset_x;
            let dragged_new_y = dragged_orig_y + offset_y;

            let dragged_grid_x = ((dragged_new_x + cfg.cell_width as f64 / 2.0)
                / (cfg.cell_width + cfg.spacing) as f64)
                .floor()
                .max(0.0) as u32;
            let dragged_grid_y = ((dragged_new_y + cfg.cell_height as f64 / 2.0)
                / (cfg.cell_height + cfg.spacing) as f64)
                .floor()
                .max(0.0) as u32;

            if let Some(dragged_state) = states.get(&*dragged_id) {
                // blocking_read: the previous try_read early-return left the
                // phase-1-removed cells un-restored, corrupting the collision map
                let dragged_geom = dragged_state.panel.blocking_read().geometry;
                let delta_grid_x = dragged_grid_x as i32 - dragged_geom.x as i32;
                let delta_grid_y = dragged_grid_y as i32 - dragged_geom.y as i32;

                for id in selected.iter() {
                    if let Some(state) = states.get(id) {
                        {
                            let panel_guard = state.panel.blocking_read();
                            let geom = panel_guard.geometry;
                            let ignore_collision = panel_guard.ignore_collision;
                            drop(panel_guard);

                            let grid_x = (geom.x as i32 + delta_grid_x).max(0) as u32;
                            let grid_y = (geom.y as i32 + delta_grid_y).max(0) as u32;

                            let snapped_x = grid_x as f64 * (cfg.cell_width + cfg.spacing) as f64;
                            let snapped_y = grid_y as f64 * (cfg.cell_height + cfg.spacing) as f64;

                            // Check collision (skip for panels with ignore_collision)
                            if !ignore_collision {
                                for dx in 0..geom.width {
                                    for dy in 0..geom.height {
                                        let cell = (grid_x + dx, grid_y + dy);
                                        if occupied.contains(&cell) {
                                            group_has_collision = true;
                                            break;
                                        }
                                    }
                                    if group_has_collision {
                                        break;
                                    }
                                }
                            }

                            new_positions.push((id.clone(), grid_x, grid_y, snapped_x, snapped_y));
                        }
                    }
                }
            }
        }

        // Apply changes
        if group_has_collision && !is_copy_mode {
            // Restore original positions (only for panels that participate in collision)
            // blocking_read: failing to restore cells would leave ghost holes
            for id in selected.iter() {
                if let Some(state) = states.get(id) {
                    let panel_guard = state.panel.blocking_read();
                    if !panel_guard.ignore_collision {
                        let geom = panel_guard.geometry;
                        for dx in 0..geom.width {
                            for dy in 0..geom.height {
                                occupied.insert((geom.x + dx, geom.y + dy));
                            }
                        }
                    }
                }
            }
        } else if !group_has_collision {
            drop(states);
            drop(selected);
            drop(occupied);
            drop(positions);
            drop(dragged_id);
            drop(cfg);

            if is_copy_mode {
                // Copy mode - create new panels
                use crate::core::Panel;

                for (old_id, grid_x, grid_y, _snapped_x, _snapped_y) in new_positions {
                    let panel_states_read = panel_states_end.borrow();
                    if let Some(state) = panel_states_read.get(&old_id) {
                        let original_panel = state.panel.clone();
                        drop(panel_states_read);

                        // Read original panel configuration using blocking_read since
                        // copy is a one-time user action (not a hot path)
                        let (
                            source_meta,
                            displayer_id,
                            panel_config,
                            background,
                            corner_radius,
                            border,
                            geometry_size,
                            scale,
                            translate_x,
                            translate_y,
                            z_index,
                            ignore_collision,
                            panel_data,
                        ) = {
                            let panel_guard = original_panel.blocking_read();
                            (
                                panel_guard.source.metadata().clone(),
                                panel_guard.displayer.id().to_string(),
                                panel_guard.config.clone(),
                                panel_guard.background.clone(),
                                panel_guard.corner_radius,
                                panel_guard.border.clone(),
                                (panel_guard.geometry.width, panel_guard.geometry.height),
                                panel_guard.scale,
                                panel_guard.translate_x,
                                panel_guard.translate_y,
                                panel_guard.z_index,
                                panel_guard.ignore_collision,
                                panel_guard.data.clone(),
                            )
                        };

                        let new_id = format!("panel_{}", uuid::Uuid::new_v4());
                        use crate::core::PanelGeometry;
                        let registry = crate::core::global_registry();

                        if let Ok(new_source) = registry.create_source(&source_meta.id) {
                            if let Ok(new_displayer) = registry.create_displayer(&displayer_id) {
                                let geometry = PanelGeometry {
                                    x: grid_x,
                                    y: grid_y,
                                    width: geometry_size.0,
                                    height: geometry_size.1,
                                };

                                let mut new_panel =
                                    Panel::new(new_id.clone(), geometry, new_source, new_displayer);
                                new_panel.background = background;
                                new_panel.corner_radius = corner_radius;
                                new_panel.border = border;
                                new_panel.scale = scale;
                                new_panel.translate_x = translate_x;
                                new_panel.translate_y = translate_y;
                                new_panel.z_index = z_index;
                                new_panel.ignore_collision = ignore_collision;
                                new_panel.data = panel_data;

                                let new_panel = Arc::new(RwLock::new(new_panel));
                                // Apply configuration
                                {
                                    let mut panel_guard = new_panel.blocking_write();
                                    let _ = panel_guard.apply_config(panel_config);
                                }

                                panels_end.borrow_mut().push(new_panel.clone());

                                if let Some(update_manager) = crate::core::global_update_manager() {
                                    update_manager.queue_add_panel(new_panel.clone());
                                }

                                // Mark cells as occupied (only if panel participates in collision)
                                if !ignore_collision {
                                    let mut occupied_write = occupied_cells_end.borrow_mut();
                                    for dx in 0..geometry_size.0 {
                                        for dy in 0..geometry_size.1 {
                                            occupied_write.insert((grid_x + dx, grid_y + dy));
                                        }
                                    }
                                    drop(occupied_write);
                                }

                                // Create UI
                                let cfg = config_end.borrow();
                                let x = grid_x as i32 * (cfg.cell_width + cfg.spacing);
                                let y = grid_y as i32 * (cfg.cell_height + cfg.spacing);
                                let width = geometry_size.0 as i32 * cfg.cell_width
                                    + (geometry_size.0 as i32 - 1) * cfg.spacing;
                                let height = geometry_size.1 as i32 * cfg.cell_height
                                    + (geometry_size.1 as i32 - 1) * cfg.spacing;
                                drop(cfg);

                                // Create displayer widget
                                let new_widget = {
                                    let panel_guard = new_panel.blocking_read();
                                    panel_guard.displayer.create_widget()
                                };
                                new_widget.set_size_request(width, height);

                                // For clock displayers, add click handler for alarm/timer management
                                attach_clock_click_handler(&new_widget, &new_panel, &displayer_id);

                                let new_background_area = DrawingArea::new();
                                new_background_area.set_size_request(width, height);

                                let panel_clone_bg = new_panel.clone();
                                let app_config_bg = app_config_end.clone();
                                let background_area_weak = new_background_area.downgrade();
                                new_background_area.set_draw_func(move |_, cr, w, h| {
                                    if let Ok(panel_guard) = panel_clone_bg.try_read() {
                                        let width = w as f64;
                                        let height = h as f64;
                                        let radius = panel_guard
                                            .corner_radius
                                            .min(width / 2.0)
                                            .min(height / 2.0);

                                        cr.new_path();
                                        if radius > 0.0 {
                                            cr.arc(
                                                radius,
                                                radius,
                                                radius,
                                                std::f64::consts::PI,
                                                3.0 * std::f64::consts::FRAC_PI_2,
                                            );
                                            cr.arc(
                                                width - radius,
                                                radius,
                                                radius,
                                                3.0 * std::f64::consts::FRAC_PI_2,
                                                0.0,
                                            );
                                            cr.arc(
                                                width - radius,
                                                height - radius,
                                                radius,
                                                0.0,
                                                std::f64::consts::FRAC_PI_2,
                                            );
                                            cr.arc(
                                                radius,
                                                height - radius,
                                                radius,
                                                std::f64::consts::FRAC_PI_2,
                                                std::f64::consts::PI,
                                            );
                                            cr.close_path();
                                        } else {
                                            cr.rectangle(0.0, 0.0, width, height);
                                        }

                                        cr.save().ok();
                                        cr.clip();
                                        let source_values = panel_guard.source.get_values();
                                        let theme = app_config_bg.borrow().resolve_theme_for(
                                            &panel_guard.theme_ref(),
                                            panel_guard.group_id(),
                                        );
                                        let _ = crate::ui::render_background_with_source_and_theme(
                                            cr,
                                            &panel_guard.background,
                                            width,
                                            height,
                                            &source_values,
                                            Some(&theme),
                                        );
                                        cr.restore().ok();

                                        if panel_guard.border.enabled {
                                            if radius > 0.0 {
                                                cr.arc(
                                                    radius,
                                                    radius,
                                                    radius,
                                                    std::f64::consts::PI,
                                                    3.0 * std::f64::consts::FRAC_PI_2,
                                                );
                                                cr.arc(
                                                    width - radius,
                                                    radius,
                                                    radius,
                                                    3.0 * std::f64::consts::FRAC_PI_2,
                                                    0.0,
                                                );
                                                cr.arc(
                                                    width - radius,
                                                    height - radius,
                                                    radius,
                                                    0.0,
                                                    std::f64::consts::FRAC_PI_2,
                                                );
                                                cr.arc(
                                                    radius,
                                                    height - radius,
                                                    radius,
                                                    std::f64::consts::FRAC_PI_2,
                                                    std::f64::consts::PI,
                                                );
                                                cr.close_path();
                                            } else {
                                                cr.rectangle(0.0, 0.0, width, height);
                                            }
                                            panel_guard.border.color.apply_to_cairo(cr);
                                            cr.set_line_width(panel_guard.border.width);
                                            cr.stroke().ok();
                                        }
                                    } else if let Some(bg_area) = background_area_weak.upgrade() {
                                        gtk4::glib::idle_add_local_once(move || {
                                            bg_area.queue_draw();
                                        });
                                    }
                                });

                                let new_overlay = Overlay::new();
                                new_overlay.set_child(Some(&new_background_area));
                                new_widget.add_css_class("transparent-background");
                                new_overlay.add_overlay(&new_widget);

                                let new_frame = Frame::new(None);
                                new_frame.set_child(Some(&new_overlay));
                                new_frame.set_size_request(width, height);

                                // Widget-level corner-radius clip + indicator background timer
                                apply_corner_radius_css(&new_frame, &new_id, corner_radius);
                                ensure_indicator_background_timer(&new_panel, &new_background_area);

                                panel_states_end.borrow_mut().insert(
                                    new_id.clone(),
                                    PanelState {
                                        widget: new_widget.clone(),
                                        frame: new_frame.clone(),
                                        panel: new_panel.clone(),
                                        selected: false,
                                        background_area: new_background_area.clone(),
                                        context_popover: None,
                                    },
                                );

                                // Setup interaction recursively via idle
                                let widget_i = new_widget.clone();
                                let frame_i = new_frame.clone();
                                let panel_i = new_panel.clone();
                                let id_i = new_id.clone();
                                let states_i = panel_states_end.clone();
                                let selected_i = selected_panels_end.clone();
                                let occupied_i = occupied_cells_end.clone();
                                let config_i = config_end.clone();
                                let container_i = container_end.clone();
                                let on_change_i = on_change_end.clone();
                                let drop_zone_i = drop_zone_end.clone();
                                let panels_i = panels_end.clone();
                                let is_dragging_i = is_dragging_end.clone();
                                let drag_preview_i = drag_preview_cells_end.clone();
                                let app_config_i = app_config_end.clone();

                                gtk4::glib::idle_add_local_once(move || {
                                    setup_copied_panel_interaction(
                                        &widget_i,
                                        &frame_i,
                                        panel_i,
                                        id_i,
                                        states_i,
                                        selected_i,
                                        occupied_i,
                                        config_i,
                                        container_i,
                                        on_change_i,
                                        drop_zone_i,
                                        panels_i,
                                        is_dragging_i,
                                        drag_preview_i,
                                        app_config_i,
                                    );
                                });

                                container_end.put(&new_frame, x as f64, y as f64);

                                // Update panel using try_write (should always succeed for new panel)
                                if let Ok(mut panel_guard) = new_panel.try_write() {
                                    let _ = panel_guard.update();
                                };
                            }
                        }
                    }
                }
            } else {
                // Move mode
                let states = panel_states_end.borrow();
                let mut occupied = occupied_cells_end.borrow_mut();

                for (id, grid_x, grid_y, snapped_x, snapped_y) in new_positions {
                    if let Some(state) = states.get(&id) {
                        if let Some(parent) = state.frame.parent() {
                            if let Ok(fixed) = parent.downcast::<Fixed>() {
                                fixed.move_(&state.frame, snapped_x, snapped_y);
                            }
                        }

                        // Update geometry and mark cells using blocking_write: drop is a
                        // one-time user action, and a contended lock previously deferred
                        // the geometry write (or skipped the occupied-cell marking),
                        // corrupting the collision map
                        let mut panel_guard = state.panel.blocking_write();
                        panel_guard.geometry.x = grid_x;
                        panel_guard.geometry.y = grid_y;
                        let ignore_collision = panel_guard.ignore_collision;
                        let geom = panel_guard.geometry;
                        drop(panel_guard);

                        // Mark new cells as occupied (only if panel participates in collision)
                        if !ignore_collision {
                            for dx in 0..geom.width {
                                for dy in 0..geom.height {
                                    occupied.insert((grid_x + dx, grid_y + dy));
                                }
                            }
                        }
                    }
                }
            }

            if let Some(ref callback) = *on_change_end.borrow() {
                callback();
            }
        }

        *drag_preview_cells_end.borrow_mut() = Vec::new();
        *is_dragging_end.borrow_mut() = false;
        drop_zone_end.queue_draw();
    });

    frame.add_controller(drag_gesture);
}

/// Helper function to delete multiple selected panels
pub(crate) fn delete_selected_panels(
    panel_ids: &[String],
    selected_panels: &Rc<RefCell<HashSet<String>>>,
    panel_states: &Rc<RefCell<HashMap<String, PanelState>>>,
    occupied_cells: &Rc<RefCell<HashSet<(u32, u32)>>>,
    container: &Fixed,
    panels: &Rc<RefCell<Vec<Arc<RwLock<Panel>>>>>,
    on_change: &Rc<RefCell<Option<Box<dyn Fn()>>>>,
) {
    log::info!("Deleting {} panels", panel_ids.len());

    for panel_id in panel_ids {
        // Close the panel's properties dialog if it is open
        crate::ui::config_tree::close_tree_properties(panel_id);

        // Remove from update manager
        if let Some(update_manager) = crate::core::global_update_manager() {
            update_manager.queue_remove_panel(panel_id.clone());
        }

        // Remove from panel states and UI
        if let Some(state) = panel_states.borrow_mut().remove(panel_id) {
            // Unparent popover BEFORE removing frame to avoid GTK finalization crash
            if let Some(popover) = &state.context_popover {
                popover.unparent();
            }

            // Clean up event controllers and action groups to prevent memory leaks
            cleanup_widget_controllers(&state.widget);
            cleanup_widget_controllers(&state.frame);
            cleanup_widget_controllers(&state.background_area);

            container.remove(&state.frame);

            // Drop the panel's corner-radius CSS provider
            remove_corner_radius_css(panel_id);

            // Clear occupied cells (only if panel participated in collision detection)
            // Delete is a one-time user action: blocking_read so contention can't
            // leave ghost cells or resurrect the panel after restart
            {
                let panel_guard = state.panel.blocking_read();
                if !panel_guard.ignore_collision {
                    let geom = panel_guard.geometry;
                    drop(panel_guard);
                    let mut occupied = occupied_cells.borrow_mut();
                    for dx in 0..geom.width {
                        for dy in 0..geom.height {
                            occupied.remove(&(geom.x + dx, geom.y + dy));
                        }
                    }
                }
            }

            // Remove from panels list (blocking_read: a skipped panel here
            // resurrects on restart because it stays in the saved config)
            panels
                .borrow_mut()
                .retain(|p| p.blocking_read().id != *panel_id);

            log::info!("Panel deleted: {}", panel_id);
        } else {
            log::warn!("Panel not found in states: {}", panel_id);
        }

        // Remove from selected set
        selected_panels.borrow_mut().remove(panel_id);
    }

    // Trigger on_change callback
    if let Some(ref callback) = *on_change.borrow() {
        callback();
    }
}

impl Default for GridLayout {
    fn default() -> Self {
        Self::new(
            GridConfig::default(),
            Rc::new(RefCell::new(crate::config::AppConfig::default())),
        )
    }
}

#[cfg(test)]
mod menu_tests {
    use super::*;

    fn labels(widget: &gtk4::Widget, out: &mut Vec<String>) {
        if !widget.is_visible() {
            return;
        }
        if let Some(label) = widget.downcast_ref::<gtk4::Label>() {
            out.push(label.text().to_string());
        }
        let mut child = widget.first_child();
        while let Some(c) = child {
            labels(&c, out);
            child = c.next_sibling();
        }
    }

    /// Next Theme is in the menu only while its action is enabled, which
    /// `add_next_theme_action` makes true for a cycling CSS panel alone.
    /// Needs a display (CLAUDE.md gotcha 25).
    #[test]
    #[ignore]
    fn next_theme_shows_only_for_a_cycling_panel() {
        gtk4::init().expect("a display");
        let window = gtk4::Window::new();
        let anchor = gtk4::Button::with_label("panel");
        window.set_child(Some(&anchor));
        let group = gtk4::gio::SimpleActionGroup::new();
        for name in ["properties", "copy_style", "delete"] {
            group.add_action(&gtk4::gio::SimpleAction::new(name, None));
        }
        let next = gtk4::gio::SimpleAction::new("next_theme", None);
        next.set_enabled(false);
        group.add_action(&next);
        anchor.insert_action_group("panel", Some(&group));
        let popover = PopoverMenu::from_model(Some(&create_panel_context_menu()));
        popover.set_parent(&anchor);
        window.present();
        let shown = |popover: &PopoverMenu| {
            popover.popup();
            let context = gtk4::glib::MainContext::default();
            let until = std::time::Instant::now() + std::time::Duration::from_millis(300);
            while std::time::Instant::now() < until {
                context.iteration(false);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            let mut out = Vec::new();
            labels(popover.upcast_ref(), &mut out);
            popover.popdown();
            out
        };
        let without = shown(&popover);
        assert!(without.contains(&"Properties...".to_string()), "{without:?}");
        assert!(!without.contains(&"Next Theme".to_string()), "{without:?}");
        next.set_enabled(true);
        let with = shown(&popover);
        assert!(with.contains(&"Next Theme".to_string()), "{with:?}");
        assert_eq!(with.len(), without.len() + 1);
    }
}
