//! WebKit Backend for CSS Template Displayer
//!
//! This module implements the CSS Template rendering using WebKitGTK.
//! It provides full HTML/CSS/JavaScript support with a WebView widget.
//!
//! Every 5 minutes, the WebView is completely destroyed and recreated
//! to prevent memory accumulation from WebKitGTK internals.

use gtk4::{glib, prelude::*, Box as GtkBox, DrawingArea, Orientation, Overlay, Widget};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use webkit6::prelude::WebViewExt;
use webkit6::{CacheModel, WebView};

use crate::displayers::css_template_backend::{DisplayData, TemplateBackend};
use crate::ui::css_template_display::{build_document, write_mapped_value, CssCycleTransition};
use rg_sens_render::css_transition::draw_transition;

/// Global shutdown flag - when set, all CSS template timers will stop
static SHUTDOWN_FLAG: AtomicBool = AtomicBool::new(false);

/// Diagnostics for the leak harness (`examples/webkit_leak.rs`): how many
/// JavaScript updates were sent, how many WebViews were recycled, and how many
/// backend timers are alive.
pub static EVAL_COUNT: AtomicU64 = AtomicU64::new(0);
pub static RECYCLE_COUNT: AtomicU64 = AtomicU64::new(0);
pub static LIVE_TIMERS: AtomicI64 = AtomicI64::new(0);

/// WebViews that are still alive (not finalized), whether or not they are
/// still in a window.
pub fn live_webviews() -> usize {
    ACTIVE_WEBVIEWS.with(|views| {
        views
            .borrow()
            .iter()
            .filter(|weak| weak.upgrade().is_some())
            .count()
    })
}

/// Memory limit handed to WebKit for each web process (MB, 0 = WebKit's own
/// default, which is a fraction of system RAM). WebKit starts releasing
/// caches at a third of the limit and does so aggressively at half.
const DEFAULT_MEMORY_LIMIT_MB: u64 = 192;

/// Value updates between WebView recycles (destroy and recreate); 0 never
/// recycles. Off by default: see where it is read.
const DEFAULT_RECYCLE_EVERY: u64 = 0;

/// Test-only override of a tuning constant through the environment.
fn env_override(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// How often the backend looks for new values to hand to the page (ms). This
/// is the update loop's base tick and the shortest interval the dialogs
/// offer, so a value is shown within a tenth of a second of its panel's
/// update and a fast item is not held back to one change a second. A tick
/// with nothing new sends nothing.
const DEFAULT_TICK_MS: u64 = 100;

/// How often the slower chores run (ms): page reloads (an applied config, the
/// hot-reload file checks) and the orphan count.
const HOUSEKEEPING_MS: u64 = 1000;

/// Number of consecutive housekeeping rounds a WebView must stay orphaned (no root)
/// before its web process is terminated. Widgets can be transiently unparented
/// (displayer swap, panel re-parenting), so terminating on the first orphan
/// tick would permanently kill a panel that still exists.
const ORPHAN_GRACE_TICKS: u32 = 5;

// Thread-local registry of active WebViews for proper shutdown.
// Uses thread_local because GTK widgets are not Send+Sync and all GTK
// operations happen on the main thread anyway.
thread_local! {
    static ACTIVE_WEBVIEWS: std::cell::RefCell<Vec<glib::WeakRef<WebView>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Register a WebView for tracking (called when created)
fn register_webview(webview: &WebView) {
    ACTIVE_WEBVIEWS.with(|views| {
        let mut views = views.borrow_mut();
        views.push(webview.downgrade());
        log::debug!(
            "Registered WebView for shutdown tracking (total: {})",
            views.len()
        );
    });
}

/// Unregister a WebView (called when destroying)
fn unregister_webview(webview: &WebView) {
    ACTIVE_WEBVIEWS.with(|views| {
        let mut views = views.borrow_mut();
        let initial_len = views.len();
        views.retain(|weak| {
            if let Some(v) = weak.upgrade() {
                !std::ptr::eq(v.as_ptr(), webview.as_ptr())
            } else {
                false
            }
        });
        let removed = initial_len - views.len();
        if removed > 0 {
            log::debug!(
                "Unregistered {} WebView(s), remaining: {}",
                removed,
                views.len()
            );
        }
    });
}

/// Signal all CSS template timers to stop AND immediately terminate all WebViews.
/// IMPORTANT: Must be called from the GTK main thread!
pub fn shutdown_all() {
    SHUTDOWN_FLAG.store(true, Ordering::SeqCst);
    log::info!("WebKit backend shutdown: terminating all WebViews immediately");

    ACTIVE_WEBVIEWS.with(|views| {
        let mut views = views.borrow_mut();
        let count = views.len();
        for weak in views.drain(..) {
            if let Some(webview) = weak.upgrade() {
                log::debug!("Terminating WebView web process");
                webview.stop_loading();
                webview.terminate_web_process();
            }
        }
        if count > 0 {
            log::info!("Terminated {} WebView web process(es)", count);
        }
    });
}

/// Static callback for evaluate_javascript that explicitly drops the result.
fn js_callback_ignore(result: Result<webkit6::javascriptcore::Value, glib::Error>) {
    drop(result);
}

/// State shared between the timer and the widget, allowing WebView replacement
struct WebViewState {
    /// The current WebView (can be replaced)
    webview: Option<WebView>,
    /// The overlay containing the WebView
    overlay: Overlay,
    /// Cancellable for JavaScript calls
    js_cancellable: gtk4::gio::Cancellable,
    /// Last HTML modification time for hot-reload
    last_html_modified: Option<std::time::SystemTime>,
    /// Last CSS modification time for hot-reload
    last_css_modified: Option<std::time::SystemTime>,
    /// Consecutive housekeeping rounds the WebView has been orphaned (no root)
    orphan_ticks: u32,
}

/// The theme cycle's transition: a picture of the theme that is leaving,
/// drawn over the WebView while the next one loads underneath and then
/// animated away (`rg_sens_render::css_transition`).
#[derive(Default)]
struct Veil {
    picture: Option<cairo::ImageSurface>,
    effect: CssCycleTransition,
    ms: u32,
    /// When the picture went up.
    held: Option<Instant>,
    /// When the new page was first seen loaded.
    loaded: Option<Instant>,
    /// When the picture began to leave.
    started: Option<Instant>,
}

/// The picture stays at least this long, so the load has begun before
/// "not loading" is taken to mean "loaded".
const VEIL_MIN_HOLD: Duration = Duration::from_millis(300);
/// After the page has loaded: time for its values to arrive and its first
/// frame to be painted.
const VEIL_SETTLE: Duration = Duration::from_millis(350);
/// How many ticks a cycle step waits for a picture of the page before it
/// reloads without a transition.
const PICTURE_TRIES: u8 = 5;
/// A page that never finishes loading does not keep the picture up.
const VEIL_MAX_HOLD: Duration = Duration::from_secs(5);

impl Veil {
    /// How far the picture has left: 0 while it is held, 1 when gone.
    fn progress(&self) -> f64 {
        self.started.map_or(0.0, |s| {
            s.elapsed().as_secs_f64() * 1000.0 / self.ms.max(1) as f64
        })
    }

    /// Whether it is time for the held picture to leave.
    fn ready(&mut self, loading: bool) -> bool {
        let Some(held) = self.held.filter(|_| self.picture.is_some() && self.started.is_none())
        else {
            return false;
        };
        if !loading && self.loaded.is_none() && held.elapsed() >= VEIL_MIN_HOLD {
            self.loaded = Some(Instant::now());
        }
        self.loaded.is_some_and(|l| l.elapsed() >= VEIL_SETTLE) || held.elapsed() >= VEIL_MAX_HOLD
    }
}

/// What `widget` shows now, as a picture. `None` when it has not been
/// drawn yet.
fn picture_of(widget: &impl IsA<Widget>) -> Option<cairo::ImageSurface> {
    let (w, h) = (widget.width(), widget.height());
    if w <= 0 || h <= 0 {
        return None;
    }
    let paintable = gtk4::WidgetPaintable::new(Some(widget));
    let snapshot = gtk4::Snapshot::new();
    gtk4::gdk::prelude::PaintableExt::snapshot(&paintable, &snapshot, w as f64, h as f64);
    let node = snapshot.to_node()?;
    let renderer = widget.native()?.renderer()?;
    let texture = renderer.render_texture(&node, None);
    let mut picture =
        cairo::ImageSurface::create(cairo::Format::ARgb32, texture.width(), texture.height())
            .ok()?;
    let stride = picture.stride() as usize;
    texture.download(&mut picture.data().ok()?, stride);
    picture.mark_dirty();
    Some(picture)
}

/// Let the held picture leave: redraw it every frame until its time is up.
fn run_veil(area: &DrawingArea, veil: &Rc<RefCell<Veil>>) {
    veil.borrow_mut().started = Some(Instant::now());
    let veil = veil.clone();
    area.add_tick_callback(move |area, _| {
        let mut v = veil.borrow_mut();
        area.queue_draw();
        if v.started.is_none() {
            // another picture went up meanwhile: its own run follows
            return glib::ControlFlow::Break;
        }
        if v.progress() >= 1.0 {
            *v = Veil::default();
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });
}

/// WebKit-based backend for CSS Template rendering
pub struct WebKitBackend;

impl WebKitBackend {
    pub fn new() -> Self {
        Self
    }
}

impl Default for WebKitBackend {
    fn default() -> Self {
        Self::new()
    }
}

/// Create and configure a new WebView
/// Send the current values again once a page has finished loading.
///
/// A value update that reaches the page before its script has run is lost, and
/// unchanged values are not sent twice, so a page whose values did not change
/// after its first tick (or after a recycle or hot reload) stayed on "--".
fn resend_values_after_load(webview: &WebView, data: &Arc<Mutex<DisplayData>>) {
    let data = data.clone();
    webview.connect_load_changed(move |_, event| {
        if event == webkit6::LoadEvent::Finished {
            if let Ok(mut data) = data.lock() {
                // Not the empty string: a page with nothing mapped has an
                // empty payload and would never get its first call.
                data.last_js_values = "\u{0}".to_string();
                data.dirty = true;
            }
        }
    });
}

fn create_webview() -> WebView {
    let limit_mb = env_override("RG_SENS_WEBKIT_MEMLIMIT_MB", DEFAULT_MEMORY_LIMIT_MB) as u32;
    let webview = if limit_mb > 0 {
        thread_local! {
            static CONTEXT: RefCell<Option<webkit6::WebContext>> = const { RefCell::new(None) };
        }
        let context = CONTEXT.with(|c| {
            c.borrow_mut()
                .get_or_insert_with(|| {
                    let mut settings = webkit6::MemoryPressureSettings::new();
                    settings.set_memory_limit(limit_mb);
                    settings.set_poll_interval(5.0);
                    webkit6::WebContext::builder()
                        .memory_pressure_settings(&settings)
                        .build()
                })
                .clone()
        });
        WebView::builder().web_context(&context).build()
    } else {
        WebView::new()
    };

    // Set cache model to DocumentViewer for minimal caching
    if let Some(context) = webview.web_context() {
        context.set_cache_model(CacheModel::DocumentViewer);
    }

    // Configure WebView settings to minimize memory usage
    if let Some(settings) = WebViewExt::settings(&webview) {
        settings.set_enable_javascript(true);
        settings.set_allow_file_access_from_file_urls(true);
        settings.set_allow_universal_access_from_file_urls(true);
        settings.set_enable_developer_extras(false);
        settings.set_enable_page_cache(false);
        settings.set_enable_html5_database(false);
        settings.set_enable_html5_local_storage(false);
        settings.set_enable_offline_web_application_cache(false);
        settings.set_enable_media(false);
        settings.set_enable_webaudio(false);
        settings.set_enable_webgl(false);
    }

    // Set transparent background
    webview.set_background_color(&gtk4::gdk::RGBA::new(0.0, 0.0, 0.0, 0.0));

    // Disable WebView's own context menu
    webview.connect_context_menu(|_, _, _| true);

    // Register for shutdown tracking
    register_webview(&webview);

    webview
}

/// Destroy a WebView completely
fn destroy_webview(webview: &WebView) {
    log::info!("Destroying WebView completely to release memory");

    // Unregister from tracking
    unregister_webview(webview);

    // Stop any loading
    webview.stop_loading();

    // Try to trigger JavaScript GC
    webview.evaluate_javascript(
        "if(typeof gc==='function')gc();window.updateValues=null;",
        None,
        None,
        None::<&gtk4::gio::Cancellable>,
        js_callback_ignore,
    );

    // Terminate the web process
    webview.terminate_web_process();
}

impl TemplateBackend for WebKitBackend {
    fn create_widget(&self, data: Arc<Mutex<DisplayData>>) -> Widget {
        // Create the overlay that will hold the WebView
        let overlay = Overlay::new();
        overlay.set_hexpand(true);
        overlay.set_vexpand(true);

        // Create event layer for catching drag/right-click events
        let event_layer = DrawingArea::new();
        event_layer.set_hexpand(true);
        event_layer.set_vexpand(true);
        event_layer.set_draw_func(|_, _, _, _| {});

        // Create initial WebView
        let webview = create_webview();
        resend_values_after_load(&webview, &data);

        // Load initial template
        let (html, base_uri) = {
            let data_guard = data.lock().ok();
            let html = data_guard
                .as_ref()
                .and_then(|d| Self::load_template(&d.shown_config()));
            let base_uri = data_guard
                .as_ref()
                .and_then(|d| Self::get_base_uri(&d.shown_config()));
            (html, base_uri)
        };

        if let Some(html_content) = html.clone() {
            webview.load_html(&html_content, base_uri.as_deref());
            if let Ok(mut data_guard) = data.lock() {
                data_guard.cached_html = Some(html_content);
            }
        }

        // Set up the overlay with WebView and event layer
        overlay.set_child(Some(&webview));
        // Between the page and the event layer: the picture of the theme a
        // cycle is leaving. It draws nothing the rest of the time.
        let veil: Rc<RefCell<Veil>> = Rc::default();
        let veil_area = DrawingArea::new();
        veil_area.set_hexpand(true);
        veil_area.set_vexpand(true);
        veil_area.set_can_target(false);
        veil_area.set_draw_func({
            let veil = veil.clone();
            move |_, cr, width, height| {
                let veil = veil.borrow();
                if let Some(picture) = &veil.picture {
                    draw_transition(
                        cr,
                        picture,
                        width as f64,
                        height as f64,
                        veil.effect,
                        veil.progress(),
                    );
                }
            }
        });
        overlay.add_overlay(&veil_area);
        overlay.add_overlay(&event_layer);

        // Initialize modification times for hot-reload
        let (last_html_modified, last_css_modified) = {
            let mut html_mod = None;
            let mut css_mod = None;
            if let Ok(data_guard) = data.lock() {
                if data_guard.config.hot_reload {
                    if let Ok(metadata) = std::fs::metadata(data_guard.shown_html()) {
                        html_mod = metadata.modified().ok();
                    }
                    if let Some(css_path) = data_guard.shown_css() {
                        if let Ok(metadata) = std::fs::metadata(css_path) {
                            css_mod = metadata.modified().ok();
                        }
                    }
                }
            }
            (html_mod, css_mod)
        };

        // Create shared state that allows WebView replacement
        let state = Rc::new(RefCell::new(WebViewState {
            webview: Some(webview),
            overlay: overlay.clone(),
            js_cancellable: gtk4::gio::Cancellable::new(),
            last_html_modified,
            last_css_modified,
            orphan_ticks: 0,
        }));

        // Set up the periodic timer for updates. Recycling the WebView every
        // N value updates was a mitigation for a web-process memory leak that
        // has since been fixed; it is off (0) and only the environment turns
        // it back on. A recycle throws the page away, and with it whatever
        // the page keeps itself (a template's history graphs).
        let tick_ms = env_override("RG_SENS_WEBKIT_TICK_MS", DEFAULT_TICK_MS).max(1);
        // The chores that need no more than a look a second keep that pace,
        // however fast values are pushed.
        let housekeeping_every = (HOUSEKEEPING_MS / tick_ms).max(1);
        let mut ticks: u64 = 0;
        let recycle_every =
            env_override("RG_SENS_WEBKIT_RECYCLE_EVERY", DEFAULT_RECYCLE_EVERY) as u32;
        LIVE_TIMERS.fetch_add(1, Ordering::Relaxed);
        let mut tick = {
            let data_clone = data.clone();
            let state_clone = state.clone();
            let event_layer_clone = event_layer.clone();
            let (veil, veil_area) = (veil.clone(), veil_area.clone());
            let mut last_effect: Option<CssCycleTransition> = None;
            // a cycle step whose reload waits for a picture: (kind, ms, tries)
            let mut pending_step: Option<(CssCycleTransition, u32, u8)> = None;
            move || {
                let housekeeping = ticks.is_multiple_of(housekeeping_every);
                ticks = ticks.wrapping_add(1);

                // Check global shutdown flag
                if SHUTDOWN_FLAG.load(Ordering::SeqCst) {
                    log::debug!("WebKit backend timer stopping: shutdown signal received");
                    let mut state = state_clone.borrow_mut();
                    state.js_cancellable.cancel();
                    if let Some(ref webview) = state.webview {
                        destroy_webview(webview);
                    }
                    state.webview = None;
                    if let Ok(mut data) = data_clone.try_lock() {
                        clear_display_data(&mut data);
                    }
                    return glib::ControlFlow::Break;
                }

                let mut state = state_clone.borrow_mut();

                // Check if we have a WebView
                if state.webview.is_none() {
                    log::debug!("WebKit backend timer stopping: no WebView");
                    return glib::ControlFlow::Break;
                }

                // Check if widget is orphaned - use pattern matching for safety
                let (is_orphaned, is_mapped) = match state.webview.as_ref() {
                    Some(webview) => (webview.root().is_none(), webview.is_mapped()),
                    None => {
                        // webview was None despite earlier check - shouldn't happen but handle gracefully
                        log::debug!("WebKit backend timer stopping: WebView disappeared");
                        return glib::ControlFlow::Break;
                    }
                };

                if is_orphaned {
                    if !housekeeping {
                        return glib::ControlFlow::Continue;
                    }
                    // Only terminate after the widget has stayed orphaned for
                    // several consecutive rounds (seconds) — transient reparents (displayer
                    // swap, panel drag) must not kill the web process.
                    state.orphan_ticks += 1;
                    if state.orphan_ticks < ORPHAN_GRACE_TICKS {
                        return glib::ControlFlow::Continue;
                    }
                    log::debug!("WebKit backend timer stopping: WebView orphaned");
                    state.js_cancellable.cancel();
                    if let Some(webview) = state.webview.take() {
                        destroy_webview(&webview);
                    }
                    if let Ok(mut data) = data_clone.try_lock() {
                        clear_display_data(&mut data);
                    }
                    return glib::ControlFlow::Break;
                }
                state.orphan_ticks = 0;

                // Skip if not visible
                if !is_mapped {
                    return glib::ControlFlow::Continue;
                }

                // The theme cycle: a theme whose time is up makes way for the
                // next, which sets `config_changed`. The deadline is a clock
                // time, so a panel that was hidden moves on once when it is
                // shown again. Next Theme from the panel menu is not kept
                // waiting for the housekeeping beat.
                let mut cycle_step = None;
                if let Ok(mut data) = data_clone.try_lock() {
                    if (housekeeping || data.cycle.asked) && data.advance_cycle(Instant::now()) {
                        let cycle = &data.config.cycle;
                        cycle_step = Some((cycle.transition, cycle.transition_time()));
                    }
                }
                if let Some((kind, ms)) = cycle_step {
                    pending_step = Some((kind, ms, 0));
                }
                // the reload below is this tick's business either way
                let housekeeping = housekeeping || pending_step.is_some();

                // A held picture leaves once the page under it is ready.
                let loading = state.webview.as_ref().is_some_and(|w| w.is_loading());
                if veil.borrow_mut().ready(loading) {
                    run_veil(&veil_area, &veil);
                }

                // Check for config change. Once a second, as the files are:
                // Panel Properties applies while a control is dragged, and
                // each apply would otherwise reload the page.
                let config_changed = housekeeping
                    && data_clone
                        .try_lock()
                        .ok()
                        .map(|d| d.config_changed)
                        .unwrap_or(false);

                // Check for hot-reload
                let mut files_changed = false;
                if !housekeeping {
                    // the files are looked at once a second
                } else if let Ok(data) = data_clone.try_lock() {
                    if data.config.hot_reload {
                        if !data.shown_html().as_os_str().is_empty() {
                            if let Ok(metadata) = std::fs::metadata(data.shown_html()) {
                                if let Ok(modified) = metadata.modified() {
                                    if state.last_html_modified != Some(modified) {
                                        state.last_html_modified = Some(modified);
                                        files_changed = true;
                                    }
                                }
                            }
                        }
                        if let Some(css_path) = data.shown_css() {
                            if let Ok(metadata) = std::fs::metadata(css_path) {
                                if let Ok(modified) = metadata.modified() {
                                    if state.last_css_modified != Some(modified) {
                                        state.last_css_modified = Some(modified);
                                        files_changed = true;
                                    }
                                }
                            }
                        }
                    }
                }

                // Reload if files changed or config changed
                if files_changed || config_changed {
                    // A cycle step with a transition: keep a picture of the
                    // theme that is up, over the page, while the next loads.
                    // Only a cycle step: an edited file or config just reloads.
                    let mut wait_for_picture = false;
                    if let Some((kind, ms, tries)) = pending_step.take() {
                        // "A different one each time": by the clock, and
                        // never the one just played.
                        let seed = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.subsec_micros() as usize);
                        let effect = match kind.effect(seed) {
                            again if again == last_effect && kind == CssCycleTransition::Random => {
                                kind.effect(seed + 1)
                            }
                            effect => effect,
                        };
                        if let Some(effect) = effect {
                            let mut veil = veil.borrow_mut();
                            // A picture still held (Next Theme pressed again
                            // before the page under it was ready) stays: the
                            // page is half loaded and not worth a picture.
                            let held = veil.picture.take().filter(|_| veil.started.is_none());
                            let picture =
                                held.or_else(|| state.webview.as_ref().and_then(picture_of));
                            if picture.is_some() {
                                last_effect = Some(effect);
                                *veil = Veil {
                                    picture,
                                    effect,
                                    ms,
                                    held: Some(Instant::now()),
                                    loaded: None,
                                    started: None,
                                };
                                veil_area.queue_draw();
                            } else {
                                *veil = Veil::default();
                                // The WebView has no frame to give just now
                                // (it happens right after a resize): try on
                                // the next ticks before reloading without.
                                if tries < PICTURE_TRIES {
                                    pending_step = Some((kind, ms, tries + 1));
                                    wait_for_picture = true;
                                }
                            }
                        }
                    }
                    if wait_for_picture {
                        // the reload is still owed: `config_changed` stays set
                    } else if let Some((html, base_uri)) = load_html_content(&data_clone) {
                        if let Some(ref webview) = state.webview {
                            webview.load_html(&html, base_uri.as_deref());
                        }
                        if let Ok(mut data) = data_clone.try_lock() {
                            data.cached_html = Some(html);
                            data.config_changed = false;
                        }
                    }
                }

                // Update values via JavaScript
                if let Ok(mut data) = data_clone.try_lock() {
                    if data.dirty {
                        data.dirty = false;

                        let js_values = build_js_values(&data);
                        let animation = (
                            data.config.animation_enabled,
                            data.config.animation_speed.clamp(0.1, 10.0),
                        );

                        if js_values != data.last_js_values {
                            data.last_js_values = js_values.clone();
                            data.js_update_count += 1;

                            // When recycling is switched on: every `recycle_every`
                            // updates, completely destroy and recreate the WebView
                            if recycle_every > 0 && data.js_update_count % recycle_every == 0 {
                                RECYCLE_COUNT.fetch_add(1, Ordering::Relaxed);
                                log::info!(
                                    "WebKit backend: recycling WebView after {} updates to release memory",
                                    data.js_update_count
                                );

                                // Clear buffers
                                let values_len = data.values.len();
                                data.values = HashMap::with_capacity(values_len);
                                data.last_js_values.clear();

                                let cached_html = data.cached_html.clone();
                                let base_uri = if !data.shown_html().as_os_str().is_empty() {
                                    data.shown_html()
                                        .parent()
                                        .map(|p| format!("file://{}/", p.display()))
                                } else {
                                    None
                                };

                                // Release the data lock before GTK operations
                                drop(data);

                                // Cancel pending JS calls
                                state.js_cancellable.cancel();

                                // Create new WebView FIRST (before touching the old one)
                                let new_webview = create_webview();
                                resend_values_after_load(&new_webview, &data_clone);

                                // Load cached HTML into new WebView before it's visible
                                if let Some(ref html) = cached_html {
                                    new_webview.load_html(html, base_uri.as_deref());
                                }

                                // Capture old webview for deferred destruction
                                let old_webview = state.webview.take();

                                // Update state with new webview
                                state.webview = Some(new_webview.clone());
                                state.js_cancellable = gtk4::gio::Cancellable::new();

                                // Defer the actual widget swap to an idle callback
                                // This ensures we're not in the middle of a frame render
                                let overlay = state.overlay.clone();
                                let event_layer = event_layer_clone.clone();
                                glib::idle_add_local_once(move || {
                                    // Atomically swap: setting new child removes the old one
                                    overlay.set_child(Some(&new_webview));
                                    // `set_child` replaces only the MAIN child, so the event
                                    // layer is still parented to this overlay. Remove before
                                    // re-adding, otherwise add_overlay re-parents an already-
                                    // parented widget (GTK assertion on every recycle).
                                    overlay.remove_overlay(&event_layer);
                                    overlay.add_overlay(&event_layer);

                                    // Now destroy the old WebView (it's already detached)
                                    if let Some(old_wv) = old_webview {
                                        destroy_webview(&old_wv);
                                    }
                                });

                                return glib::ControlFlow::Continue;
                            }

                            // Normal JS update
                            if let Some(ref webview) = state.webview {
                                EVAL_COUNT.fetch_add(1, Ordering::Relaxed);
                                let js_call = format!(
                                    "if (window.rgSetMotion) {{ window.rgSetMotion({}, {}); }} \
                                     if (window.updateValues) {{ window.updateValues({{{}}}); }}",
                                    animation.0, animation.1, js_values
                                );
                                webview.evaluate_javascript(
                                    &js_call,
                                    None,
                                    None,
                                    Some(&state.js_cancellable),
                                    js_callback_ignore,
                                );
                            }
                        }
                    }
                }

                glib::ControlFlow::Continue
            }
        };
        glib::timeout_add_local(Duration::from_millis(tick_ms), move || {
            let flow = tick();
            if flow == glib::ControlFlow::Break {
                LIVE_TIMERS.fetch_sub(1, Ordering::Relaxed);
            }
            flow
        });

        // Wrap in a Box so we return a stable widget reference
        let container = GtkBox::new(Orientation::Vertical, 0);
        container.append(&overlay);
        container.upcast()
    }
}

/// Build JavaScript values string from display data
fn build_js_values(data: &DisplayData) -> String {
    let mut entries =
        Vec::with_capacity(data.config.mappings.len() + data.layout_mappings.len());

    for mapping in data.config.mappings.iter().chain(&data.layout_mappings) {
        let mut value = String::new();
        write_mapped_value(&data.values, mapping, &mut value);

        // Serialize via serde_json: unlike hand-rolled escaping this handles
        // newlines, CR, control chars, etc. (one multi-line value would
        // otherwise syntax-error the whole updateValues payload). JSON string
        // output is valid JS for all these cases.
        let quoted = serde_json::to_string(&value).unwrap_or_else(|_| "\"--\"".to_string());
        entries.push(format!("\"{}\": {}", mapping.index, quoted));
    }

    entries.sort();
    entries.join(", ")
}

/// Load HTML content from config
fn load_html_content(data: &Arc<Mutex<DisplayData>>) -> Option<(String, Option<String>)> {
    let mut data_guard = data.try_lock().ok()?;
    // the panel's config with the files of the theme on show
    let config = data_guard.shown_config();
    let from_file = !config.html_path.as_os_str().is_empty() && config.html_path.exists();

    let base_uri = if from_file {
        config
            .html_path
            .parent()
            .map(|p| format!("file://{}/", p.display()))
    } else {
        None
    };

    let html = if from_file {
        fs::read_to_string(&config.html_path).ok()
    } else {
        config.embedded_html.clone()
    };

    let css = config.css_path.as_ref().and_then(|p| {
        if p.exists() {
            fs::read_to_string(p).ok()
        } else {
            None
        }
    });

    html.map(|h| {
        // A hot-reloaded template may have changed its prototypes.
        data_guard.refresh_layout(&h);
        (build_document(&h, &config, css.as_deref()), base_uri)
    })
}

/// Clear all buffers in DisplayData to release memory.
///
/// NOTE: `cached_prefix_set` is intentionally NOT cleared — it is only populated
/// in `DisplayData::default()` and never rebuilt, and the same DisplayData Arc is
/// reused if the widget is recreated. Clearing it would filter out every value
/// forever ("--" until restart).
fn clear_display_data(data: &mut DisplayData) {
    data.values.clear();
    data.values.shrink_to_fit();
    data.cached_html = None;
    data.last_js_values = String::new();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::css_template_display::PlaceholderMapping;
    use crate::ui::css_template_display::{detect_placeholders, extract_placeholder_defaults};
    use serde_json::Value;

    fn mapped(values: &HashMap<String, Value>, field: &str) -> String {
        let mapping = PlaceholderMapping {
            index: 0,
            slot_prefix: "group1_12".to_string(),
            field: field.to_string(),
            format: Some("{:.0}".to_string()),
        };
        let mut out = String::new();
        write_mapped_value(values, &mapping, &mut out);
        out
    }

    #[test]
    fn max_and_min_read_the_slot_limits() {
        let mut values = HashMap::new();
        values.insert("group1_12_value".to_string(), Value::from(1240.4));
        values.insert("group1_12_max_limit".to_string(), Value::from(2400.0));
        assert_eq!(mapped(&values, "value"), "1240");
        assert_eq!(mapped(&values, "max"), "2400");
        assert_eq!(mapped(&values, "min"), "--");
    }

    /// The shipped Art Deco, Art Nouveau, Steampunk, Neon, LCARS-style, Warrior, Leather & Wood, LCD, Victorian, Mughal Peacock, Bauhaus, Gothic, Western and Japandi examples: every placeholder they
    /// use has an auto-configure entry, the numbering has no holes, the two
    /// share one mapping, and none loads anything from the network.
    #[test]
    fn example_panels_are_fully_configured() {
        let deco = include_str!("../../examples/art_deco_panel.html");
        let nouveau = include_str!("../../examples/art_nouveau_panel.html");
        let steampunk = include_str!("../../examples/steampunk_panel.html");
        for (html, count) in [(deco, 74u32), (nouveau, 74), (steampunk, 74)] {
            let placeholders = detect_placeholders(html);
            assert_eq!(placeholders, (0..count).collect::<Vec<u32>>());
            let defaults = extract_placeholder_defaults(html);
            for index in &placeholders {
                assert!(
                    defaults.contains_key(index),
                    "placeholder {index} has no default"
                );
            }
            assert!(!html.contains("fonts.googleapis.com"));
        }
        // Neon writes every value from its script (no `{{N}}` in its markup);
        // its config block alone names the same 74 placeholders.
        let neon = include_str!("../../examples/neon_panel.html");
        assert!(detect_placeholders(neon).is_empty());
        assert!(!neon.contains("fonts.googleapis.com"));
        let deco = extract_placeholder_defaults(deco);
        assert_eq!(extract_placeholder_defaults(neon).len(), deco.len());
        // LCARS adds per-core load (74-89) and the year (90) to the shared 74.
        let lcars = include_str!("../../examples/lcars_panel.html");
        assert!(detect_placeholders(lcars).is_empty());
        assert!(!lcars.contains("fonts.googleapis.com"));
        assert_eq!(extract_placeholder_defaults(lcars).len(), 91);
        // Warrior keeps the shared 74 and, like Neon, writes them from script.
        let warrior = include_str!("../../examples/warrior_panel.html");
        assert!(detect_placeholders(warrior).is_empty());
        assert!(!warrior.contains("fonts.googleapis.com"));
        assert_eq!(extract_placeholder_defaults(warrior).len(), deco.len());
        let leather = include_str!("../../examples/leather_wood_panel.html");
        assert!(detect_placeholders(leather).is_empty());
        assert!(!leather.contains("fonts.googleapis.com"));
        assert_eq!(extract_placeholder_defaults(leather).len(), deco.len());
        // LCD adds per-core load (74-89, as LCARS) and the alarm indicator
        // (91; 90 is the year on LCARS, and a kept binding would light ALM).
        let lcd = include_str!("../../examples/lcd_panel.html");
        assert!(detect_placeholders(lcd).is_empty());
        assert!(!lcd.contains("fonts.googleapis.com"));
        let lcd_defaults = extract_placeholder_defaults(lcd);
        assert_eq!(lcd_defaults.len(), 91);
        assert!(!lcd_defaults.contains_key(&90));
        // Victorian adds the year, on 90 as LCARS has it.
        let victorian = include_str!("../../examples/victorian_panel.html");
        assert!(detect_placeholders(victorian).is_empty());
        assert!(!victorian.contains("fonts.googleapis.com"));
        let victorian_defaults = extract_placeholder_defaults(victorian);
        assert_eq!(victorian_defaults.len(), deco.len() + 1);
        assert_eq!(victorian_defaults[&90].field, "year");
        // Mughal Peacock has the year on 90 too.
        let mughal = include_str!("../../examples/mughal_peacock_panel.html");
        assert!(detect_placeholders(mughal).is_empty());
        assert!(!mughal.contains("fonts.googleapis.com"));
        let mughal_defaults = extract_placeholder_defaults(mughal);
        assert_eq!(mughal_defaults.len(), deco.len() + 1);
        assert_eq!(mughal_defaults[&90].field, "year");
        // So has Bauhaus.
        let bauhaus = include_str!("../../examples/bauhaus_panel.html");
        assert!(detect_placeholders(bauhaus).is_empty());
        assert!(!bauhaus.contains("fonts.googleapis.com"));
        let bauhaus_defaults = extract_placeholder_defaults(bauhaus);
        assert_eq!(bauhaus_defaults.len(), deco.len() + 1);
        assert_eq!(bauhaus_defaults[&90].field, "year");
        // And Gothic.
        let gothic = include_str!("../../examples/gothic_panel.html");
        assert!(detect_placeholders(gothic).is_empty());
        assert!(!gothic.contains("fonts.googleapis.com"));
        let gothic_defaults = extract_placeholder_defaults(gothic);
        assert_eq!(gothic_defaults.len(), deco.len() + 1);
        assert_eq!(gothic_defaults[&90].field, "year");
        // Western keeps to the shared 74.
        let western = include_str!("../../examples/western_panel.html");
        assert!(detect_placeholders(western).is_empty());
        assert!(!western.contains("fonts.googleapis.com"));
        assert_eq!(extract_placeholder_defaults(western).len(), deco.len());
        // Japandi has the year on 90.
        let japandi = include_str!("../../examples/japandi_panel.html");
        assert!(detect_placeholders(japandi).is_empty());
        assert!(!japandi.contains("fonts.googleapis.com"));
        let japandi_defaults = extract_placeholder_defaults(japandi);
        assert_eq!(japandi_defaults.len(), deco.len() + 1);
        assert_eq!(japandi_defaults[&90].field, "year");
        // Glass & Gumdrop and Filigree keep to the shared 74.
        let gumdrop = include_str!("../../examples/gumdrop_panel.html");
        let filigree = include_str!("../../examples/filigree_panel.html");
        for plain in [gumdrop, filigree] {
            assert!(detect_placeholders(plain).is_empty());
            assert!(!plain.contains("fonts.googleapis.com"));
            assert_eq!(extract_placeholder_defaults(plain).len(), deco.len());
        }
        // Brutalist has the year on 90.
        let brutalist = include_str!("../../examples/brutalist_panel.html");
        assert!(detect_placeholders(brutalist).is_empty());
        assert!(!brutalist.contains("fonts.googleapis.com"));
        let brutalist_defaults = extract_placeholder_defaults(brutalist);
        assert_eq!(brutalist_defaults.len(), deco.len() + 1);
        assert_eq!(brutalist_defaults[&90].field, "year");
        // Hi-Fi, Atomic, Nixie, Memphis, Cockpit, Porcelain, Watch, Submarine, Railway, Camera,
        // Embroidery, Paper and PCB keep to the shared 74;
        // Blueprint has the year on 90.
        let hifi = include_str!("../../examples/hifi_panel.html");
        let atomic = include_str!("../../examples/atomic_panel.html");
        let blueprint = include_str!("../../examples/blueprint_panel.html");
        let nixie = include_str!("../../examples/nixie_panel.html");
        let memphis = include_str!("../../examples/memphis_panel.html");
        let cockpit = include_str!("../../examples/cockpit_panel.html");
        let porcelain = include_str!("../../examples/porcelain_panel.html");
        let watch = include_str!("../../examples/watch_panel.html");
        let submarine = include_str!("../../examples/submarine_panel.html");
        let railway = include_str!("../../examples/railway_panel.html");
        let camera = include_str!("../../examples/camera_panel.html");
        let embroidery = include_str!("../../examples/embroidery_panel.html");
        let paper = include_str!("../../examples/paper_panel.html");
        let pcb = include_str!("../../examples/pcb_panel.html");
        let glass = include_str!("../../examples/glass_panel.html");
        let bricks = include_str!("../../examples/bricks_panel.html");
        let aquarium = include_str!("../../examples/aquarium_panel.html");
        let fairground = include_str!("../../examples/fairground_panel.html");
        let mosaic = include_str!("../../examples/mosaic_panel.html");
        let workbench = include_str!("../../examples/workbench_panel.html");
        let bakery = include_str!("../../examples/bakery_panel.html");
        let knit = include_str!("../../examples/knit_panel.html");
        let observatory = include_str!("../../examples/observatory_panel.html");
        let greenhouse = include_str!("../../examples/greenhouse_panel.html");
        let jukebox = include_str!("../../examples/jukebox_panel.html");
        let lighthouse = include_str!("../../examples/lighthouse_panel.html");
        let sushi = include_str!("../../examples/sushi_panel.html");
        let switchboard = include_str!("../../examples/switchboard_panel.html");
        let apothecary = include_str!("../../examples/apothecary_panel.html");
        let billiards = include_str!("../../examples/billiards_panel.html");
        let cellar = include_str!("../../examples/cellar_panel.html");
        let clockmaker = include_str!("../../examples/clockmaker_panel.html");
        let letterpress = include_str!("../../examples/letterpress_panel.html");
        let chart = include_str!("../../examples/chart_panel.html");
        let jeweller = include_str!("../../examples/jeweller_panel.html");
        let swiss = include_str!("../../examples/swiss_panel.html");
        let softglass = include_str!("../../examples/softglass_panel.html");
        let neobrutalist = include_str!("../../examples/neobrutalist_panel.html");
        let darkline = include_str!("../../examples/darkline_panel.html");
        let bento = include_str!("../../examples/bento_panel.html");
        let duotone = include_str!("../../examples/duotone_panel.html");
        let isometric = include_str!("../../examples/isometric_panel.html");
        let editorial = include_str!("../../examples/editorial_panel.html");
        let risograph = include_str!("../../examples/risograph_panel.html");
        let terrain = include_str!("../../examples/terrain_panel.html");
        let clay = include_str!("../../examples/clay_panel.html");
        let stickers = include_str!("../../examples/stickers_panel.html");
        let liquid = include_str!("../../examples/liquid_panel.html");
        let terminal = include_str!("../../examples/terminal_panel.html");
        let transit = include_str!("../../examples/transit_panel.html");
        let lowpoly = include_str!("../../examples/lowpoly_panel.html");
        let opart = include_str!("../../examples/opart_panel.html");
        let holographic = include_str!("../../examples/holographic_panel.html");
        let orbits = include_str!("../../examples/orbits_panel.html");
        let glitch = include_str!("../../examples/glitch_panel.html");
        let heatmap = include_str!("../../examples/heatmap_panel.html");
        let watercolour = include_str!("../../examples/watercolour_panel.html");
        let pride = include_str!("../../examples/pride_panel.html");
        let web20 = include_str!("../../examples/web20_panel.html");
        let aero = include_str!("../../examples/aero_panel.html");
        let y2k = include_str!("../../examples/y2k_panel.html");
        let profile = include_str!("../../examples/profile_panel.html");
        let desk92 = include_str!("../../examples/desk92_panel.html");
        let desk95 = include_str!("../../examples/desk95_panel.html");
        let desk09 = include_str!("../../examples/desk09_panel.html");
        for panel in [
            hifi, atomic, blueprint, nixie, memphis, cockpit, porcelain, watch, submarine, railway,
            camera, embroidery, paper, pcb, glass, bricks, aquarium, fairground, mosaic, workbench,
            bakery, knit, observatory, greenhouse, jukebox, lighthouse, sushi, switchboard,
            apothecary, billiards, cellar, clockmaker, letterpress, chart, jeweller, swiss, softglass, neobrutalist, darkline, bento, duotone, isometric, editorial, risograph, terrain, clay, stickers, liquid, terminal, transit, lowpoly, opart, holographic, orbits, glitch, heatmap, watercolour, pride, web20, aero, y2k, profile, desk92, desk95, desk09,
        ] {
            assert!(detect_placeholders(panel).is_empty());
            assert!(!panel.contains("fonts.googleapis.com"));
        }
        for plain in [
            hifi, atomic, nixie, memphis, cockpit, porcelain, watch, submarine, railway, camera,
            embroidery, paper, glass, bricks, aquarium, fairground, mosaic, workbench, bakery,
            knit, observatory, greenhouse, jukebox, lighthouse, sushi, switchboard, apothecary,
            billiards, cellar, clockmaker, letterpress, chart, jeweller, swiss, softglass, neobrutalist, darkline, bento, duotone, isometric, editorial, risograph, terrain, clay, stickers, liquid, terminal, transit, lowpoly, opart, holographic, orbits, glitch, heatmap, watercolour, pride, web20, aero, y2k, profile, desk92, desk95, desk09,
        ] {
            assert_eq!(extract_placeholder_defaults(plain).len(), deco.len());
        }
        // PCB adds the chips' identity on 92-95: model and vendor of the CPU
        // and GPU, read from their temperature sensors' slots.
        let pcb_defaults = extract_placeholder_defaults(pcb);
        assert_eq!(pcb_defaults.len(), deco.len() + 4);
        for (index, source, field) in [
            (92, "cpu", "model"),
            (93, "cpu", "vendor"),
            (94, "gpu", "model"),
            (95, "gpu", "vendor"),
        ] {
            let default = &pcb_defaults[&index];
            assert_eq!(
                (default.source.as_str(), default.field.as_str()),
                (source, field)
            );
            assert_eq!(
                (default.metric.as_str(), default.instance),
                ("temperature", 1)
            );
        }
        let blueprint_defaults = extract_placeholder_defaults(blueprint);
        assert_eq!(blueprint_defaults.len(), deco.len() + 1);
        assert_eq!(blueprint_defaults[&90].field, "year");
        for other in [
            nouveau, steampunk, neon, lcars, warrior, leather, lcd, victorian, mughal, bauhaus,
            gothic, western, japandi, gumdrop, filigree, brutalist, hifi, atomic, blueprint, nixie,
            memphis, cockpit, porcelain, watch, submarine, railway, camera, embroidery, paper, pcb,
            glass, bricks, aquarium, fairground, mosaic, workbench, bakery, knit,
            observatory, greenhouse, jukebox, lighthouse, sushi, switchboard, apothecary,
            billiards, cellar, clockmaker, letterpress, chart, jeweller, swiss, softglass, neobrutalist, darkline, bento, duotone, isometric, editorial, risograph, terrain, clay, stickers, liquid, terminal, transit, lowpoly, opart, holographic, orbits, glitch, heatmap, watercolour, pride, web20, aero, y2k, profile, desk92, desk95, desk09,
        ] {
            let other = extract_placeholder_defaults(other);
            for (index, default) in &deco {
                assert_eq!(
                    (&default.source, &default.field),
                    (&other[index].source, &other[index].field),
                    "placeholder {index} differs between the panels"
                );
            }
        }
    }
}
