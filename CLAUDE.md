# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project Overview

rg-Sens is a Rust port of the Python gSens system monitoring dashboard. It provides a customizable grid-based interface for visualizing system metrics (CPU, GPU, memory, temperatures, etc.) using GTK4 and Cairo rendering.

**Key characteristics:**
- Performance-critical: Target <5% CPU idle, <50MB memory
- GTK4 UI with Cairo rendering for custom visualizations
- Trait-based plugin architecture separating data collection from visualization
- Thread-safe design using `Arc<Mutex<T>>` for GTK compatibility

## Build Commands

```bash
# Development build (slightly optimized for faster iteration)
cargo build

# Release build (full optimizations)
cargo build --release

# Run the application
cargo run

# Run with NVIDIA GPU support disabled
cargo run --no-default-features

# Check compilation without building
cargo check

# Run tests
cargo test

# Format code
cargo fmt

# Run linter
cargo clippy
```

## Code Architecture

### Core Trait System

The architecture separates **data collection** from **visualization** through two main traits:

**DataSource trait** (`crates/core/src/data_source.rs`, re-exported via `crate::core`):
- Collects system metrics (CPU, GPU, memory, etc.)
- Must be `Send + Sync` for multi-threaded updates
- Implements `update()` to refresh data and `get_values()` to expose data as JSON
- Implements `fields()` to describe available data fields with metadata
- Implements `configure()` to accept source-specific configuration
- Examples: `CpuSource`, `GpuSource`, `MemorySource` in `crates/sources/src/`

**Displayer trait** (`crates/core/src/displayer.rs`, re-exported via `crate::core`):
- Visualizes data from any source
- Must be `Send + Sync` despite GTK widget usage
- Creates GTK widgets via `create_widget()` and renders via Cairo in `draw()`
- Examples: `TextDisplayer`, `BarDisplayer`, `ArcDisplayer` in `src/displayers/`

### Critical Threading Pattern

**IMPORTANT:** GTK widgets are NOT thread-safe, but the `Displayer` trait requires `Send + Sync`. The solution:

```rust
pub struct MyDisplayer {
    id: String,
    name: String,
    data: Arc<Mutex<DisplayData>>,  // Use Arc<Mutex>, NOT RefCell
}

// create_widget() should NOT store the DrawingArea widget
fn create_widget(&self) -> Widget {
    let drawing_area = DrawingArea::new();
    let data_clone = self.data.clone();

    drawing_area.set_draw_func(move |_, cr, width, height| {
        if let Ok(data) = data_clone.lock() {
            // Render using data...
        }
    });

    drawing_area.upcast()
}
```

**Why:** Storing GTK widgets directly breaks `Send + Sync`. Instead, store data in `Arc<Mutex<T>>` and create widgets on-demand. See `src/displayers/text.rs`, `src/displayers/bar.rs`, or `src/displayers/arc.rs` for reference implementations.

### Registration Pattern

All sources and displayers must be registered in their respective `mod.rs` files:

```rust
// In src/displayers/mod.rs
mod my_displayer;
pub use my_displayer::MyDisplayer;

pub fn register_all() {
    global_registry().register_displayer("my_id", || Box::new(MyDisplayer::new()));
}

// In src/sources/mod.rs
mod my_source;
pub use my_source::MySource;

pub fn register_all() {
    global_registry().register_source("my_id", || Box::new(MySource::new()));
}
```

Registration happens in `src/main.rs` at startup. If a displayer/source doesn't appear in the UI, check that it's registered.

### Panel System

**Panel** (`src/core/panel.rs`): Combines one source + one displayer
- Has geometry (x, y, width, height in grid cells)
- Has background configuration (solid color, gradient, image, or polygon)
- Has corner radius and border configuration
- Managed by `GridLayout` (`src/ui/grid_layout.rs`)
- Updated by `UpdateManager` (`src/core/update_manager.rs`)

**Update flow:**
1. `UpdateManager` calls `source.update()` periodically
2. Source fetches fresh system data
3. Panel calls `displayer.update_data(source.get_values())`
4. GTK triggers redraw, calling `displayer.draw()`

### UI Widget Architecture

**Configuration Widgets:** Each complex UI component has a paired config widget:
- `crates/render/src/background.rs` (rendering) + `src/ui/background_config_widget.rs` (UI)
- `src/ui/css_template_display.rs` (config types) + `src/ui/css_template_config_widget.rs` (UI)
- Every other displayer, the two clocks and the ten themed combo frames included, has no widget: its config implements `Schema` and the tree dialog renders it (gotcha 15)

**Pattern:** Rendering code is separate from GTK configuration UI. Rendering modules export:
- Data structures (e.g., `BarDisplayConfig`, `ArcDisplayConfig`)
- Render function (e.g., `pub fn render_bar(cr: &Context, config: &BarDisplayConfig, ...)`)

Config widgets create UI controls and call the render function in a preview `DrawingArea`.

### Cairo Rendering

All custom visualizations use Cairo (`cairo-rs`):
- Bar displays: `crates/render/src/bar_display.rs`
- Arc gauges: `crates/render/src/arc_display.rs`
- Backgrounds: `crates/render/src/background.rs` (gradients, images, polygons)
- Themed combo rendering: `crates/render/src/*_display.rs`
- Custom displayers: `src/displayers/*/draw()`

**Key Cairo patterns:**
```rust
// Save/restore state for isolated drawing
cr.save().ok();
cr.set_source_rgba(r, g, b, a);
cr.rectangle(x, y, width, height);
cr.fill().ok();
cr.restore().ok();

// Gradients
let gradient = cairo::LinearGradient::new(x1, y1, x2, y2);
gradient.add_color_stop_rgba(0.0, r, g, b, a);
gradient.add_color_stop_rgba(1.0, r, g, b, a);
cr.set_source(&gradient).ok();

// Arcs (for circular gauges)
cr.arc(center_x, center_y, radius, start_angle, end_angle);
cr.stroke().ok();
```

### GTK4 Modernization

**CRITICAL:** This project avoids deprecated GTK widgets:
- ❌ `Dialog` → ✅ `Window` + `HeaderBar`
- ❌ `FileChooserDialog` → ✅ `FileDialog`
- ❌ `ComboBoxText` → ✅ `DropDown` + `StringList`

When creating new UI components, use modern GTK4 APIs. See the `FileDialog` usage in `src/ui/background_config_widget.rs` or `src/ui/css_template_config_widget.rs` for reference implementations replacing deprecated `FileChooserDialog`.

### Configuration System

**Config location:** `~/.config/rg-sens/config.json` (respects `$XDG_CONFIG_HOME`)

**Structure:**
```rust
// src/config/settings.rs
pub struct AppConfig {
    pub window: WindowConfig,
    pub grid: GridConfig,
    pub panels: Vec<PanelConfig>,
}
```

**Serialization:** Uses `serde` + `serde_json`. All configs implement `Serialize + Deserialize`.

**Migration:** v1→v2 config migration is handled inline in `src/config/settings.rs` (`AppConfigV1::migrate_to_v2`).

**Panel Properties (tree dialog):** `src/ui/config_tree/` — tree of nodes (`node.rs`), lazily built editor pages (`pages.rs`), live commit with a 50 ms debounce and Revert (`state.rs`). The dialog assembles a `PanelData` from the editors and calls `GridLayout::apply_panel_data`, the single path that applies a panel config to the grid (collision-checked resize, source/displayer recreation via `Panel::update_from_data`, widget swap, theme push, redraw, dirty flag). Editors without a change signal (today only the test source widget) are polled while visible. Combo source edits keep their child sources through `ComboSource::reconcile_children` and `SharedSourceManager::reconfigure_or_recreate`. The source's `groups[]` is the single owner of a combo's group count, item counts and size weights; the frame's copies are a cache written by `DisplayerConfig::sync_group_structure` at apply and at panel creation (loading adopts pre-Phase-2 frame weights into the source once). A schema-driven displayer's sections are child nodes of Display (`DisplayEditor::sections`), like a combo frame's pages, and its list items (text lines) are child nodes beneath them (`EditorPage` paths resolved by `state::resolve_page_node`; the editor reports structural edits through `set_on_sections_changed`, titles are live via `page_title`). A combo item's children are its Source node (the slot's source editor, only when the source has one) and the display sections of its current display type, text lines beneath them (`NodeKind::{ItemSource, ItemSection}`); the tree derives those from the frame JSON alone (`schema::tree_pages` via `ComboDisplayEditor::item_pages`, the same paths `SchemaEditor::for_tree` registers) so no item editor is built until one of the item's pages is opened (`State::ensure_item_editor`), and items start folded (`collapse_items`; `select_node` unfolds the way to a hidden node). The Theme node always shows the generic theme editor (`GlobalThemeWidget`, with a Preset dropdown of `ComboThemeConfig::palette_presets` for the displayer and the built-ins): a shared reference (Inherit/Global/Named) shows the resolved theme, and editing it detaches the panel to `Inline` (`State::detach_theme_if_edited`, which compares the editor payload with `theme_baseline`, the value last pushed — never with the current resolution). Library themes are edited only in the Themes & Groups window.

**Themes and groups:** `AppConfig.global_theme` plus a user library `AppConfig.themes` (name → `ComboThemeConfig`; built-in presets come from `ComboThemeConfig::builtin_presets()` and are not stored) and `AppConfig.groups` (`PanelGroup`). Every panel carries a `ThemeRef` (`Inherit` | `Global` | `Named` | `Inline`) and an optional `group_id`; resolution is panel → group → global via `AppConfig::resolve_theme_for` / `ThemeLibrary::resolve` (`crates/types/src/theme.rs`). Edited in the Themes & Groups window (`src/ui/themes_groups_dialog.rs`, context menu "Themes & Groups…"). See `docs/config-ui-redesign.md`.

**Saving:** All config writes go through `write_atomic()` in `src/config/mod.rs` (temp file + fsync + rename) — never `std::fs::write` a config file directly; a crash mid-write must not be able to truncate user data.

## Module Organization

This is a Cargo workspace. The GTK-free logic lives in `crates/`; the main crate holds GTK UI and orchestration.

```
crates/
├── core/           # DataSource + Displayer traits, registry, constants (no GTK)
├── types/          # Serde config types shared across crates
├── render/         # Pure Cairo rendering (bar/arc/background/themed *_display.rs, render_cache)
├── sources/        # Data sources: cpu, memory, disk, network, gpu/, fan_speed,
│                   #   system_temp, claude.rs + claude_auth.rs, combo, static_text, uptime
└── audio/          # Alarm/timer sound playback

src/
├── core/           # Panel, UpdateManager, SharedSourceManager, AnimationManager,
│                   #   TimerAlarmManager (+ re-exports of crates/core traits)
├── sources/        # GTK-adjacent sources (clock.rs drives the timer manager)
├── displayers/     # Displayer impls wiring sources to crates/render rendering
├── ui/             # GTK components: grid_layout.rs (drag-drop grid),
│                   #   config_tree/ (Panel Properties), window_settings_dialog.rs,
│                   #   themes_groups_dialog.rs, editor_registry.rs,
│                   #   config_tree/{schema_editor,field_editors}.rs (schema rows,
│                   #   named field editors), [component]_config_widget.rs config UIs,
│                   #   custom_color_picker.rs
├── config/         # AppConfig load/save (atomic writes), defaults, v1→v2 migration
├── plugin/         # Future: dynamic plugin loading
├── lib.rs          # Library exports
└── main.rs         # Application entry point + main window setup
```

## Important Patterns

### Adding a New Displayer

1. Create `src/displayers/my_displayer.rs`:
```rust
use crate::core::{ConfigOption, ConfigSchema, Displayer};
use std::sync::{Arc, Mutex};

pub struct MyDisplayer {
    id: String,
    name: String,
    data: Arc<Mutex<DisplayData>>,
}

#[derive(Clone)]
struct DisplayData {
    config: MyConfig,
    value: f64,
}

impl Displayer for MyDisplayer {
    fn create_widget(&self) -> Widget {
        let drawing_area = DrawingArea::new();
        let data = self.data.clone();
        drawing_area.set_draw_func(move |_, cr, w, h| {
            if let Ok(d) = data.lock() {
                // Render...
            }
        });
        drawing_area.upcast()
    }
    // ... other trait methods
}
```

2. Register in `src/displayers/mod.rs`
3. Implement `rg_sens_types::schema::Schema` for the display config and register `SchemaDisplayEditor::create("my_id", MyConfig::props(), fields)` in `src/ui/editor_registry.rs` (gotcha 15); sections become tree child nodes, and a hand-written widget is only needed for what no schema kind or field editor can express

### Adding a New Data Source

1. Create `src/sources/my_source.rs`:
```rust
use crate::core::{DataSource, FieldMetadata, SourceMetadata};

pub struct MySource {
    metadata: SourceMetadata,
    values: HashMap<String, Value>,
    system: System,  // Or other system API
}

impl DataSource for MySource {
    fn metadata(&self) -> &SourceMetadata {
        &self.metadata
    }

    fn fields(&self) -> Vec<FieldMetadata> {
        vec![
            FieldMetadata::new("value", "Value", "Description", FieldType::Numerical, FieldPurpose::Value),
            // ... more fields
        ]
    }

    fn update(&mut self) -> Result<()> {
        self.system.refresh_all();
        // Update self.values...
        Ok(())
    }

    fn get_values(&self) -> HashMap<String, Value> {
        self.values.clone()
    }

    fn configure(&mut self, config: &HashMap<String, Value>) -> Result<()> {
        // Handle source-specific configuration
        Ok(())
    }
}
```

2. Register in `src/sources/mod.rs`
3. Implement `rg_sens_types::schema::Schema` for the config and register `SchemaSourceEditor::create("my_id", MyConfig::props())` in `src/ui/editor_registry.rs` (see gotcha 15); a hand-written widget is only needed for what no schema kind or field editor can express

### Widget Callbacks with State

GTK callbacks need `'static` lifetime. Use `Rc<RefCell<T>>` for mutable state:

```rust
let state = Rc::new(RefCell::new(MyState::default()));
let state_clone = state.clone();

button.connect_clicked(move |_| {
    let mut s = state_clone.borrow_mut();
    s.value += 1;
});
```

For async operations (like color pickers), spawn on the main context:

```rust
gtk4::glib::MainContext::default().spawn_local(async move {
    if let Some(color) = ColorPickerDialog::pick_color(window, current).await {
        // Update state...
    }
});
```

### Animation in Displayers

All animations go through the global `AnimationManager` (`src/core/animation_manager.rs`). Register via `register_animation()`:

```rust
use crate::core::register_animation;

register_animation(drawing_area.downgrade(), move || {
    if let Ok(mut data) = data_for_animation.try_lock() {
        // Animation logic (lerp, etc.)
        needs_redraw  // return true if widget needs redraw
    } else {
        false  // Lock contended, skip this frame
    }
});
```

**Key design:**
- Single repeating `timeout_add_local_full` timer at `Priority::DEFAULT_IDLE` (user input takes priority); a `timer_active` flag prevents duplicates and the timer stops (`ControlFlow::Break`) when no entries remain
- `tick()` retains entries, dropping dead (weak `upgrade()` fails) or orphaned (`root().is_none()`) widgets
- Adaptive frame rate: 60fps when animating; idle mode skip-counts frames (~4fps) once nothing has animated recently
- Animation ticks must refresh their elapsed-time timestamp on EVERY tick (not only while animating) and cap the step factor at 1.0 — see `src/displayers/bar.rs` — otherwise the first frame after idle overshoots the target

## Performance Considerations

- **Update frequency:** Default 1 second, configurable per panel
- **Parallel updates:** Sources update concurrently via tokio
- **Smart redraws:** Only redraw when data changes (check `needs_redraw()`)
- **Profile compilation:** Dev builds use `opt-level = 1` for faster debug iterations
- **Animation:** Use 60fps cap (16ms) for smooth animations without excessive CPU usage

## Common Gotchas

1. **Importing from core:** Use `crate::core::{Displayer, ...}`, not `crate::Displayer`
2. **GTK thread safety:** Never store GTK widgets in `Send + Sync` structs
3. **Deprecated widgets:** Always check GTK4 docs before using UI components
4. **Gradient/color stops:** Must be sorted by position (0.0 to 1.0)
5. **Panel registration:** Forgetting to register in `mod.rs::register_all()` will make it invisible in UI
6. **Cairo state:** Always `save()`/`restore()` to avoid polluting other draws
7. **Temperature sensors:** AMD Ryzen uses `Tctl`/`Tccd` labels, Intel uses `Package`/`Core`
8. **GPU detection:** GPU backends are initialized once at startup via `once_cell::Lazy` - changes to GPU hardware require app restart
9. **Multi-GPU systems:** GPU sources use an index to select which GPU to monitor (defaults to 0)
10. **AMD GPU support:** Uses sysfs files (`/sys/class/drm/card*/device/*`) - may require permissions on some systems
11. **Signal handler memory leaks:** GTK signal handlers (like `connect_map`) that capture container clones create reference cycles. Store the `SignalHandlerId` and call `container.disconnect(handler_id)` during cleanup to break the cycle
12. **RefCell + GTK signals:** Never call `dialog.close()` or similar GTK methods while holding a `borrow_mut()` on a RefCell - the resulting signal handlers may try to borrow the same RefCell, causing a panic. Extract the value first, release the borrow, then call the GTK method
13. **NEVER use `std::thread::sleep` on the GTK main thread** — freezes all event processing (context menus, auto-hide, drawing). Use `blocking_read()` instead of `try_read()` + `sleep()` loops; it returns as soon as the lock is released (~1ms vs 10ms fixed intervals)
14. **Lock strategy:** For `std::sync::Mutex` in draw functions, use `lock()` (not `try_lock()`) — `update_data()` holds the lock < 1ms, and painting transparent on contention causes visible flicker. Use `try_lock()` only in animation tick callbacks (skipping a frame is invisible). For `tokio::sync::RwLock`, use `blocking_read()` for one-time user actions (dialog open, save, copy, context menu). Never silently skip user-initiated operations via `try_read()` + `continue`
15. **Displayer/source editor registration:** every source and displayer needs an editor factory in `src/ui/editor_registry.rs::register_all_editors()` (a thin adapter over its `*_config_widget.rs`); the Panel Properties dialog (`src/ui/config_tree/`) finds editors only through that registry, and that is the only wiring a new source or displayer needs in the UI. A source whose config implements `rg_sens_types::schema::Schema` (`fn props()`) needs no widget at all: register `SchemaSourceEditor::create(id, Type::props())`, get dynamic lists through `register_choice_provider` (`DynamicChoice` stores the string, `IndexChoice` the position), put anything a plain kind cannot express behind `PropKind::Custom { editor }` + `register_field_editor` in `config_tree/field_editors.rs` (a field editor may read and write several keys; its `FieldContext::set` is silent while loading), a `Vec` of structs behind `PropKind::List`, and add a `check_props_fit::<Type>()` test next to the props. Every source but `test`/`combination` is an example; `claude` shows a stateful footer (`create_with_footer`). Displayers take the same route through `SchemaDisplayEditor::create(id, Type::props(), fields)`: `Prop.section` groups become child nodes of Display (`DisplayEditor::sections`), theme-aware values use `PropKind::Color` / `PropKind::ColorStops` / `PropKind::Font` (a linear `ColorStops` names its sibling angle through `angle_key`, so the gradient editor owns the angle control and its preview rotates; never add a separate angle row; it names its sibling "use the theme gradient" boolean through `theme_key`, which gives the row a Theme gradient toggle — the flag is additive, skipped when false, resolved only through `theme::resolve_stops`, and takes the theme's stops while the field keeps its own stops and angle; a whole panel background that follows the theme is `BackgroundType::ThemeGradient`), field bindings `PropKind::Field`, nested structs `PropKind::Object`, internally tagged enums `PropKind::Variant` (each variant carries a full `template`, applied on switch), plain colours `PropKind::Rgba`, plain family+size fonts `PropKind::PlainFont { size_key }`, the text overlay is `PropKind::Object { props: TextOverlayConfig::props() }`, and a whole `BackgroundConfig` is the `background` field editor; every non-themed displayer is an example. A themed combo frame goes through `SchemaComboEditor::create(id, Frame::props(), fields)` (`config_tree/schema_combo.rs`: the combo surface over the frame's JSON, item pages from `combo_items.rs`, each group's item orientation on its Group page through `ComboDisplayEditor::{group_orientation,set_group_orientation}` rather than a Layout row); all ten themed frames are examples; the only hand-written display widget left is css_template. A value whose stored unit does not suit a built-in row gets a small field editor rather than a new kind (`radius_font`: the analog clock's number font size is a fraction of the radius, shown as a percentage because the theme font selector's size spin starts at 6)
16. **Popover cleanup:** Defer `popover.unparent()` in `connect_destroy` handlers via `gtk4::glib::idle_add_local_once` to avoid re-entrancy during widget teardown
17. **Animation priority:** Use `glib::Priority::DEFAULT_IDLE` for animation timers and incremental widget building (`idle_add_local_full`) so user input events are always processed first
18. **Sensor identity (`fan_speed` / `system_temp`):** a sensor's unique **label** is its identity in saved configs; `sensor_index` is only read for label-less legacy configs. Discovery is in `crates/sources/src/hwmon.rs` (hwmon read directly, list sorted by driver/device/channel, colliding labels get a suffix of progressively more specific identity: PCI address, then leaf device, then channel, then a `[raw N]` last resort; fans keep a raw-order map for legacy indices). `resolve_*_index()` returns `Option` — a saved label that matches nothing means "N/A" plus a warning in the config widget, never a silent fallback to whatever sensor sits at the index. Temperature labels must stay byte-identical to sysinfo's format (`format_temp_label`), since that is what older configs contain. Both sources edit through the `fan_sensor` / `temp_sensor` field editors (`config_tree/field_editors.rs`) over `src/ui/sensor_picker.rs`: row 0 is a placeholder because GTK's `DropDown::set_selected(INVALID_LIST_POSITION)` is a verified no-op, so "nothing selected" needs a real row — and a real row also guarantees that any later pick changes the selection and fires `notify::selected`. On load the editor resolves the saved pair and writes it back normalised (label filled in, index current) only when it matched; the `Some` defaults for `min_limit`/`max_limit` are deliberate (a config without limits draws as 0 once the value passes 100)
19. **Per-instance state in sources must be cheap:** a combination panel instantiates one child source per slot (a real config here had ~27 per panel, six of them Claude Usage), and a *new* instance is created on every Apply. Anything expensive — a filesystem walk, a parse of large files, a network fetch, sysinfo discovery — belongs in a process-wide `Lazy` static shared by all instances (`claude.rs` `TRANSCRIPTS`/`USAGE_CACHE`, `shared_sensors.rs`, `disk.rs` `SHARED_DISKS`, `hwmon.rs` discovery), ideally throttled and only run for the metrics that need it. The shared-source update loop is sequential, so one 1.5 s first update per instance showed up as a 9 s startup stall and a 3 s stall after every Apply
20. **Theme resolution invariant:** a combo displayer's `frame.theme` is a *resolved cache*, written by `Panel::apply_resolved_theme`, and the panel's `ThemeRef` is the truth. Push themes through `config_helpers::apply_resolved_themes` (or `Panel::apply_resolved_theme`), never by writing `global_theme`/`frame.theme` by hand; `GridLayout::add_panel` and `GridLayout::apply_panel_data` push for the panel they handle, so a panel never renders with an unresolved frame theme. A themed config widget's `set_theme` must also refresh its own Theme tab (`refresh_theme_tab`, with `on_change` suppressed) — `set_config` alone updating those controls is how the tree dialog showed stale colours. The `"global_theme"` config key is what standalone displayers (`displayers::apply_global_theme` and the per-displayer readers) match on; keep the name. Because the Phase-0 properties dialog still edits `frame.theme` directly, `Panel::to_data()` copies it back into an `Inline` ref (`sync_inline_theme`). Loading migrates by **key absence** (`raw["panels"][i]["theme"]` missing ⇒ combos become `Inline`), not by value, so a new combo saved as `Inherit` is not re-migrated.
21. **Combo item fields are short ids; item display types follow the source:** a content item is rendered against the slot's values with the `"{slot}_"` prefix stripped (`time`, not `group1_1_time`), so its field pickers get `config_tree/util.rs::item_fields` (the renderer's `caption`/`value`/`unit`/`numerical_value` plus the source's own ids) — feeding them `slot_fields`/`combo_fields` (the combo-wide prefixed ids the frame-level editor uses) makes every line bound through them render nothing; `PanelData::sync_group_structure` strips stray prefixes from saved lines. The "Display as" list is `combo_items::types_for_source` (clock ⇒ Text/Analog, everything else the metric types) and the stored type is coerced to one the source offers on dialog load, on a source switch and in the item editor (`coerce_display_as`), so the dropdown row always matches the model. The Analog face is `ContentDisplayType::ClockAnalog` + `ContentItemConfig::clock_analog_config`, drawn by `combo_displayer_base::render_content_clock` in both content paths; its Icon section is filtered out (`clock_item_props`) because only the standalone clock draws the alarm/timer icon.
22. **Group title bars and item copy/paste:** every combo frame carries `group_titles: Vec<GroupTitleConfig>` (`crates/types/src/combo.rs`, parallel to the group weights and orientations, swapped with them by `swap_groups`, carried by `TransferableComboConfig`); `render_group_title` (`crates/render/src/group_title.rs`) draws the bar inside the group's rectangle before its items on both content paths (`combo_generic.rs`, `lcars_combo.rs`) and returns the height the items lose, so dividers and layout caches are untouched. The bar is edited on the Group page through `ComboDisplayEditor::{group_title,set_group_title}` with a `SchemaEditor` kept in `State::group_editors` (cleaned with the Content pages, themed by `propagate_theme`). Material's `group_headers`/`draw_group_card` are dead code. A whole item (slot source + caption + `ContentItemConfig`) is the clipboard's `ComboItemClip` (Copy/Paste Item on the item page: `State::copy_item` / `paste_item`, which coerces the display type and runs `structure_changed`); every pasted displayer config goes through `State::load_display_config` (group sync, prefix strip, resolved theme, item editors rebuilt). The arc's `fill` (solid/gradient) is additive: a config without the key is a gradient.
23. **Combo poll cadence and item intervals:** a combo panel is polled at `ComboSourceConfig::poll_interval_ms()`, the fastest of its Content interval and any slot's own `update_interval_ms` (the row on the item's Source page), and `ComboSource::update` refreshes a child only once its own interval has passed (`child_last_update`, 10 ms tolerance for poll jitter), so an item's interval is honoured whether it is faster or slower than the panel's. `SourceConfig::update_interval_ms()` returns the poll interval for combos; that is what the scheduler, the shared-source manager and the config hash use. The update loop's base tick is 100 ms (`main.rs`), the minimum the dialogs offer; sysinfo refuses to recompute CPU usage within 200 ms of the last reading (`MINIMUM_CPU_UPDATE_INTERVAL`), so CPU-backed items cannot go faster than that. A Level Bar item renders through `render_content_bar` at the item's fixed height (switching to it makes the bar segmented, `combo_items::write_display_as`); a Core Bars item's `animate` switch is honoured in combos (`update_core_bars`) while its speed row is hidden (`core_bars_item_props`) because the frame's speed drives the shared tick.
24. **Retro Terminal and Fighter HUD frames have no colour of their own:** header, dividers, brackets and glow are drawn from `theme.color1` (dim and bright variants derived in the renderer), so the chrome always matches the content items and follows a group or global theme. The phosphor / HUD colour variations are Theme-node presets (`ComboThemeConfig::palette_presets`, built from `PhosphorColor::palette` / `HudColorPreset::palette`); the `phosphor_color` / `hud_color` fields are legacy inputs only — absent from `props()`, skipped when default, folded into an Inline theme once on load by `config::settings::adopt_frame_color_preset`. Don't add a frame-level colour row that bypasses the theme: Phase 4b did that by accident and the two halves of the panel drifted apart.
25. **CSS Template bindings:** the Bindings page (`src/ui/css_template_config_widget.rs`, `BindingsPage`) derives its rows from the template (`css_template_display::bindings`: placeholders that share a slot are one row) and finds a mapping by its placeholder `index`, never by position in `mappings`; there is no add, remove or renumber. A binding names its slot as a string, so `State::reorder` remaps it (`combo::reorder::remap_*`); a slot that is gone stays bound and is flagged ("sensor removed"). The page reaches the dialog through `editor_registry::SlotHost` (create a slot, lend the one inline source settings editor, read live values); the inline editor and the item's Source page edit the same slot config and are kept in step by `State::{inline_source_changed, sync_inline_source}`. `SlotConfig::source_config` is always the source's fields flat, never under `{id}_config` (the combo source adds that wrapper; `SlotConfig::unwrap_legacy_config` repairs slots an older Scan stored wrapped, which ran on their source's defaults). Picking a template with Browse asks two questions (`after_pick` decides, `ask_after_pick` asks): load the same-named `.css` beside it unless it is loaded already, then run Scan Placeholders (the routine the button shares through `ScanHook`) when the template has placeholders; they hang off the picker, never the path entry's `changed`, which `set_config` fires on every dialog open. Two `#[ignore]`d tests render and drive the page on a headless display (`gtk4-broadwayd :7`, then `GDK_BACKEND=broadway BROADWAY_DISPLAY=:7 GSK_RENDERER=cairo cargo test --lib bindings_page_interactions -- --ignored`, and `bindings_page_preview` with `BINDINGS_PNG=<file>` the same way; one test per run, since GTK belongs to the thread that initialised it).
26. **CSS Template options and fit:** a template declares its settings in an `rg-template-options` JSON block (`css_template_display::extract_template_options`: choice / number / color / toggle); the Display tab's `OptionsPane` shows them and stores non-default values in `CssTemplateDisplayConfig::options`. They reach the page only as a validated `:root{}` block (`options_css`: declared `--names`, values the option accepts) appended after the template's stylesheet by `build_document`, the one function every loader goes through; an option change reloads the page, so scripts may read their settings once. Keep each `default` equal to the stylesheet's value (`example_panel_options_match_their_stylesheets`). Sizing is in the injected bridge script and opt-in: `<meta name="rg-design-size">` scales the page to the panel (`--rg-fit`, the script's default `cover`: fill and crop), `<meta name="rg-layouts">` lists the size the design needs with each number of columns (an entry's column count is its width over the first one's; `480x1920 960x1060 1440x775 2880x450` is 1x6, 2x3, 3x2, 6x1 for six groups), the one that can be shown largest is chosen (`--rg-columns` forces a count) and the page gets `--rg-w`/`--rg-h`, `--rg-cols` and `data-rg-columns`. `--rg-fit: fill` (asked for by the user in Nov 2026 for current and future panels) gives the page a box with the panel's own proportions and leaves the stretching to the page's CSS: a `.groups` grid of `repeat(var(--rg-cols), 1fr)` columns with `align-content: stretch`, title strip and footer outside it, full-page artwork that covers any box. Every example panel is built that way with `fill` as its default (LCARS has three frames, so one to three columns); the guide's table lists how each kind of full-page artwork follows the box (patterns, side strips cut with `preserveAspectRatio="xMinYMin slice"`, corner SVGs, CSS rims, Warrior's script-drawn frame). A full-page noise texture (`feTurbulence` on a 100% rect) must carry `data-rg-bake`: WebKit recomputes an SVG filter over its whole region on every repaint (Western's web process used about 40% of a core with values changing each second, under 2% baked), so the bridge draws a marked element once into a PNG `<image>` put before it in the same `<svg>` and redraws it only when that svg changes size; `example_panels_bake_their_full_page_textures` checks the examples. `examples/webkit_leak.rs` (`size=`, `snapshot=`, `values=`, `options=`, `resize=` to give the widget new sizes as the grid does) renders a template through the real WebKit backend; WebKit draws nothing under broadway, so that needs the real display.
27. **Combo panels draw as layers:** a plain `DrawingArea` is one render node, so one item that changes made GTK record, rasterise and upload the whole panel on every animation frame (a 480x1920 LCARS panel with one 100 ms item took 85% of a core). The combo displayers' widget is a `LayerCanvas` (`src/displayers/layer_canvas.rs`, a `DrawingArea` subclass whose `snapshot()` runs a closure): the frame with its dividers, each group title, each content item and the overlay are layers of a `LayerSink`, each with a `LayerKey` that covers everything its drawing reads, and a layer whose key is unchanged hands GTK the same render node again, which GSK neither rasterises nor uploads. `LayerSink::direct` draws the same layers straight to a Cairo context (`render_to_context`, previews). The item code is shared (`combo_displayer_base`: `draw_content_item`, `content_item_key`, `core_bar_item_values`); `config_version` stands for the config and theme, the slot's values for the item data, and the glide position goes in only for the types that draw it. **A new input to `draw_content_item` must go into `content_item_key`**, or the item keeps its old picture. A glide value is snapped to what the item can show (`shown_glide` → `shown_value` of the bar, arc and core bars renderers: a segmented display changes only when another segment lights, counted as `(value * count).ceil()` everywhere) and the snapped value is used for both the key and the drawing; a segmented style that uses the value any other way must stay out of `shown_value` (the arc's Progressive colour mode does), and each `shown_value` has a test that sweeps the value range against the unsnapped drawing. The panel transform is applied inside each layer's Cairo drawing, not as a GSK transform (that resamples text); a layer is measured on a recording surface bounded to the widget (an unbounded one gives a `paint()` no extent, which dropped Material's frame), and a layer redrawn many times a second is measured four times a second. Two `#[ignore]`d display tests take saved panels through a sequence of updates and compare the layered picture with one full-size node: `cargo test --lib themed_layers_match -- --ignored` and `cargo test --lib lcars_layers_match -- --ignored` (one per run; `LAYER_TEST_PNG=<dir>` keeps both pictures). What remains is the cost of a frame: about 25% of a core for one panel while an item glides at 60 fps. The animation manager's `Animation manager: … active` line (`-d 1`) comes every 300 ticks, so the time between two of them is the frame rate a layout actually gets: two 480x1920 combo panels with 100 ms items went from 21 a second at 81% of the main thread to 53 at 52%.
28. **CSS Template value push:** the WebKit backend looks for new values every 100 ms (`DEFAULT_TICK_MS`, the update loop's base tick) and sends only what changed; page reloads (an applied config, the hot-reload file checks) and the orphan count stay on a one-second beat (`HOUSEKEEPING_MS`), because Panel Properties applies while a control is dragged and the orphan grace is counted in rounds. A tick with nothing new costs a lock and a flag; on a layout whose templates have 100 ms slots the main thread measured the same with the push at 100 ms as at one second.
29. **Drag resize:** a selected panel is resized by dragging its edges or corners. One capture-phase `GestureDrag` on the grid container (`GridLayout::setup_resize_interaction`) sees a press before the panel's own gestures and claims it only on the edge band of a selected panel (`grid_resize::hit_edges`: inside the panel, at most 8 px and a quarter of a side, so a one-cell panel can still be moved; never with Ctrl held, which is toggle / copy / window move), so none of the three panel-construction paths has any resize wiring. The drag shows the drop preview (`resize_origin` keeps the panel's own cells from turning it red) and release goes through `GridLayout::set_panel_geometry`, the geometry-only path (`apply_panel_data` takes position from the live panel and cannot move a left or top edge). An open Panel Properties dialog adopts the live geometry in `State::build_data` before it reads its size rows, so its next commit does not undo the drag. The arithmetic is in `src/ui/grid_resize.rs` with tests; the gesture itself has no automated test.
30. **CSS Template custom layouts:** a template that declares prototypes (`<template data-rg-widget>` / `data-rg-group>`, the `<!--rg-groups N-M-->` region; `src/ui/css_template_layout.rs`, guide section "Custom Layouts") can be shown with the user's own groups and widgets. `CssTemplateDisplayConfig::layout` (`CssLayoutConfig`, additive, unwritten while default) holds only presentation: `custom`, per-group title / style, per-slot `CssWidgetChoice` (kind, size, colour, `pos`), and `item_counts`, a cache of the source's `groups[]` written by `sync_group_structure`. A group is a grid of square cells (asked for by the user, Nov 2026): small 1x1, medium 2x2, large 4x4 (`span_of`), or any block up to 8 cells a side that the user drags its edges to (`CssWidgetChoice::span`, set only when the block is not a size's square; `LayoutSpec::block_of`; such a widget is drawn from the prototype of its kind whose stated proportions fill the block best; the page judges that by the cells' real shape from `rg-group-size`, the dialog's `colors_of` by square cells, so a kind's prototypes should offer the same colours), each widget at the cell the user dragged it to on the Group page's board (`State::css_layout_board`) or, unplaced, at the first free spot (`place`, the one function the board and the page share). `expand_layout` builds the groups into the page inside `build_document`, before load, so template scripts see ordinary markup; each `{{field}}` token gets a placeholder from 1000 up and the bindings are derived (`DisplayData::layout_mappings`), never stored. Each prototype states the size it is drawn at (`data-rg-width` / `data-rg-height`) and the bridge script scales its `.rg-fit` box to its cells, so every kind comes in every size; the box is out of flow (absolute), because cells sized by their content overflowed the group. Each cell holds every prototype of its widget's kind (the chosen one first, the rest `data-rg-off`: `visibility: hidden`, never `display: none`, so template scripts can still measure them; placeholders shared) and the bridge's `choose()` shows the one that fills the real cell best (8% hysteresis), because a group's weight makes its cells far from the shape `rg-group-size` predicts. Cells have no gap: each `.rg-item` has 4 px padding and the bridge fits inside it, because a block spanning N cells would hold N - 1 gaps (a short group's 16-row grid collapsed to 0 px rows). Widgets are keyed by slot name, so `State::reorder` swaps them (`CssLayoutConfig::swap_*`); a board drop writes the cell of every widget of the group so auto-placed ones stay put. The dialog coerces every slot to a widget its source is offered in `State::build_data` (`coerce_layout`; `LayoutSpec::default_widget` is the policy for a fresh layout); the Group and Item pages rebuild their layout rows on `map` because pages are cached. A group draws at most 6 widgets (`CSS_LAYOUT_MAX_ITEMS`); the kind `none` ("Not shown", `HIDDEN`) keeps a slot bound but out of the groups, and is the default for a slot the template binds only outside its region. A widget may offer colours (`data-rg-colors`, the `{{color}}` token; unset, they take turns through the group). The Bindings tab is insensitive while a custom layout is on. Every example panel has prototypes (LCARS builds a frame per group) (`example_panels_with_prototypes_build_a_scanned_layout` checks each); a template script must read ids from attributes for its widgets to be reusable. A fresh layout (`default_widget`) is the first kind at medium beside the second kind in 2x1 blocks; `data-rg-default-for` makes a widget the first choice for a source without excluding others; `data-rg-stretch` lets a widget widen to its cells after scaling to their height (the bridge keeps its drawn width as the least); group weights are cached in `CssLayoutConfig::weights` (written by `sync_group_structure`, empty while equal) and become `grid-row: span` on each generated group (marked `data-rg-span`; the bridge's `weigh()` takes the grid's row gap out and puts one gap below each group but a last-row one, since a span of K rows holds K - 1 gaps), edited on the Content page's group board (`group_weight_board` over `src/ui/group_board.rs`: the panel's shape in cells, a weight being whole quarters (`span_of`), groups stacked by the frame's `DisplayerConfig::group_direction` or placed in the CSS page's columns as CSS grid auto-placement does, `page_columns` repeating the bridge's choice; drag a block's far edge to resize, onto another to swap) for every combo panel; shells get `{{title}}`, `{{index}}`, `{{parity}}` and are not scaled. `webkit_leak scan=on|custom` sets a panel up as Scan Placeholders does, with made-up values. Core bars (`data-rg-widget="cores"`, every example panel, CPU items only) are `data-rg-optional` (offered after the general kinds, never a default) and repeat their `<!--rg-cores-->` region once per core inside `expand_layout` (`expand_cores`: `{{core}}` → `core{i}_level`, the CPU source's per-core usage or, when its field is Frequency, per-core frequency, scaled by `core_max`; the count is `CpuSource::get_cached_core_count`, asked only when a template has such a region, and `webkit_leak cores=N` overrides it); the bridge, not the panel script, sets each bar's `--rg-v` from `data-rg-level` / `data-rg-max`, and the caption is a plain `data-placeholder`, because each panel's own script fills only its own widgets; the bars have no CSS transition (a 0.5 s glide of 64 bars each second cost LCARS 25% + 25% of a core, `webkit_leak jitter=on cores=N` measures it). The Layout switch has an `#[ignore]`d display test (`layout_switch_hands_the_groups_to_content`); the board and the Group / Item rows are not click-tested.
31. **Item source settings and the combo model:** in Panel Properties an item's source settings live in its item editor until commit; `State::combo_source` (the model) gets them through `absorb_item_sources`, called by `with_combo` before every model change and by `build_data`. Anything that rebuilds item editors from the model (`structure_changed` → `drop_item_pages`) therefore sees current settings; before Nov 2026 a structural change (item added, another item's source switched, reorder, pasted display config) silently brought back the settings the slot had at dialog open. After a reorder the editors are filed under their old slot names until the deferred rebuild: `item_editors_stale` stops them being read back by name meanwhile. Never absorb in `drop_item_pages` itself: a slot just rewritten through `with_combo` (a pasted item) would be overwritten by its old editor.
32. **CSS Template theme cycle:** `CssTemplateDisplayConfig::cycle` (`CssCycleConfig`, additive, unwritten while default; the Cycle tab, `src/ui/css_template_cycle_pane.rs`) shows other templates in turn with the panel's own bindings / custom layout / options: every theme file of a folder by name, or the user's ordered `entries` with optional seconds each. `CssCycleConfig::sequence` reads the disk and pairs a template with the same-named stylesheet (`theme_files`; a lone `.css` restyles the panel's own template), `next_theme` is the order policy. **The position is runtime state** (`DisplayData::cycle`, an `Instant` deadline): `config.html_path` / `css_path` always hold what the user saved (the default theme), and every loader reads the files on show through `DisplayData::{shown_html, shown_css, shown_config}`. Never write the shown theme into `config` (it is what `get_typed_config` saves and what `apply_config` compares to skip a reload), and a new loader that reads `config.html_path` directly shows the default theme forever. `advance_cycle` runs in the WebKit backend's one-second housekeeping and sets `config_changed`, so a switch is an ordinary page reload; `apply_config` keeps the theme that is up when the cycle part and the template path are unchanged (`restart_cycle(keep)`). Only the fields `CssCycleConfig::same_sequence` compares make a new cycle; a change of timing or transition keeps the theme that is up. `manual` turns the clock off (`due` is `None`); the panel menu's Next Theme (`grid_layout::add_next_theme_action`, the one helper all three menu construction paths call; its item is `hidden-when: action-disabled` and the action's enabled state is looked up on the popover's `show`) applies the command key `CSS_CYCLE_NEXT_KEY` to the displayer, which sets `cycle.asked`; the tick advances on it without waiting for housekeeping. A cycle step (never a hot reload or an applied config) plays `cycle.transition`: the backend takes a picture of the WebView (`picture_of`, the `render_texture` path), shows it on the `Veil` overlay between the page and the event layer, loads the next page underneath, and once that has loaded and settled (`Veil::ready`, 5 s at most) animates the picture away from a frame-clock tick callback with `rg_sens_render::css_transition::draw_transition` (`ease` is the one easing function; pixel tests beside it). One WebView throughout: a second would double the web process. `picture_of` now and then finds the WebView without a frame to give (seen just after a resize), so a step retries for `PICTURE_TRIES` ticks before reloading plainly; a picture still held when Next Theme comes again is kept. Do not hide the WebView (`set_opacity(0)`) under the held picture: tried, and afterwards the WebView intermittently drew nothing. `webkit_leak cycle=DIR transition=iris transition_ms=4000` with a snapshot timed into the transition shows it. `#[ignore]`d display test: `cycle_tab_edits_the_cycle` (`CYCLE_PNG=<file>` keeps a picture), run as in gotcha 25.

## GPU Support

### Multi-Vendor Architecture

The GPU source (`src/sources/gpu/`) supports multiple GPU vendors through a backend trait system:

- **Backend trait** (`src/sources/gpu/backend.rs`): Defines common GPU operations
- **NVIDIA backend** (`src/sources/gpu/nvidia.rs`): Uses `nvml-wrapper` (optional feature)
- **AMD backend** (`src/sources/gpu/amd.rs`): Uses sysfs files
- **Detection** (`src/sources/gpu/detector.rs`): Auto-detects available GPUs at startup

**Key features:**
- Automatic GPU detection at startup (cached for lifetime of app)
- Multi-GPU support (select GPU by index)
- Field selection (temperature, utilization, memory, power, fan speed)
- Unit conversion (Celsius/Fahrenheit/Kelvin for temps, MB/GB for memory)
- Auto-detect limits or manual configuration

**Disabling NVIDIA support:**
```bash
cargo build --no-default-features
```

## Dependencies

**Core:**
- `gtk4`: UI framework (v4.10+ features)
- `cairo-rs`: 2D graphics rendering
- `tokio`: Async runtime for updates
- `sysinfo`: Cross-platform system info

**Optional:**
- `nvml-wrapper`: NVIDIA GPU support (feature: `nvidia`, enabled by default)

**Build time:** Requires GTK4 dev libraries (`libgtk-4-dev` on Debian/Ubuntu)

## Testing

Run tests with:
```bash
cargo test
```

For verbose output:
```bash
cargo test -- --nocapture
```

Run with logging:
```bash
RUST_LOG=debug cargo test
```

## Art Deco Frame Renderer

`crates/render/src/art_deco_display.rs` draws every ornament filled or double-ruled, sized from the configured widths plus a panel-size unit, and coloured from the resolved theme colours (`metal_gradient` derives dark–bright–dark metal from the configured colour; never use gold constants). The layout contract is fixed: frame inset `border_width + 4`, content inset `content_padding` plus the header height, groups separated by `divider_extent()`; a divider motif must fit that band (group frames reduce it). Preview headlessly, no display needed:

```bash
cargo run --example art_deco_preview -- /tmp/deco [panel.json]
```

It renders a saved panel (default `examples/Art Deco.json`) and one contact sheet per style enum through `GenericComboDisplayerShared::render_to_context`; a saved Retro Terminal or Fighter HUD panel (`examples/RetroTerminal.json`, `examples/HUD.json`) renders as `current_full.png` only. Look at the PNGs before and after touching the drawing code. New enum variants are appended and listed in `ArtDecoFrameConfig::props()` (the schema is the only editor; `check_props_fit` verifies every listed option, so a variant left out of the list is simply not offered).
