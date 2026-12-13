//! CSS Template display configuration types

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Configuration for a placeholder mapping
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaceholderMapping {
    /// Placeholder index (0, 1, 2...)
    pub index: u32,
    /// Slot prefix from combo source (e.g., "group1_1")
    pub slot_prefix: String,
    /// Field to use (e.g., "value", "caption", "unit", "percent")
    pub field: String,
    /// Optional format string (e.g., "{:.1}%")
    #[serde(default)]
    pub format: Option<String>,
}

impl Default for PlaceholderMapping {
    fn default() -> Self {
        Self {
            index: 0,
            slot_prefix: String::new(),
            field: "value".to_string(),
            format: None,
        }
    }
}

/// Default configuration for a placeholder (from template)
///
/// This defines what source type and field a placeholder expects,
/// allowing auto-configuration when the template is loaded.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PlaceholderDefault {
    /// Human-readable description/hint for this placeholder
    #[serde(default)]
    pub hint: String,
    /// Source type ID (e.g., "cpu", "gpu", "memory", "clock", "disk")
    #[serde(default)]
    pub source: String,
    /// What the slot must measure, as the source's own field name
    /// (`"temperature"`, `"memory_used"`, `"download_speed"`); compared
    /// ignoring case and underscores. Empty accepts any slot of the source.
    #[serde(default)]
    pub metric: String,
    /// Which matching slot: 0 takes the next one no other placeholder has
    /// taken, N the Nth (so several placeholders can read one slot).
    #[serde(default)]
    pub instance: u32,
    /// Field to use from the source (e.g., "value", "caption", "unit", "time")
    #[serde(default = "default_field")]
    pub field: String,
    /// Optional format string (e.g., "{:.1}%")
    #[serde(default)]
    pub format: Option<String>,
}

fn default_field() -> String {
    "value".to_string()
}

/// Configuration for the CSS Template displayer
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CssTemplateDisplayConfig {
    /// Path to the HTML template file
    #[serde(default)]
    pub html_path: PathBuf,
    /// Optional path to external CSS file
    #[serde(default)]
    pub css_path: Option<PathBuf>,
    /// Mappings from placeholder indices to data sources
    #[serde(default)]
    pub mappings: Vec<PlaceholderMapping>,
    /// Enable hot-reload when template files change
    #[serde(default = "default_hot_reload")]
    pub hot_reload: bool,
    /// Background color for the WebView (RGBA)
    #[serde(default = "default_background_color")]
    pub background_color: [f64; 4],
    /// Enable CSS animations
    #[serde(default = "default_animation_enabled")]
    pub animation_enabled: bool,
    /// Animation speed multiplier
    #[serde(default = "default_animation_speed")]
    pub animation_speed: f64,
    /// Embedded HTML content (used when no file is specified)
    #[serde(default)]
    pub embedded_html: Option<String>,
    /// Embedded CSS content (used when no file is specified)
    #[serde(default)]
    pub embedded_css: Option<String>,
    /// Values chosen for the options the template declares
    /// (`rg-template-options`), by option id. An option at its default has
    /// no entry; entries for options the current template does not declare
    /// are kept but not applied.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub options: std::collections::BTreeMap<String, String>,
    /// The user's own arrangement of groups and widgets, for a template that
    /// declares widget prototypes. Off (and not written) by default: the
    /// template's own layout is shown.
    #[serde(default, skip_serializing_if = "CssLayoutConfig::is_default")]
    pub layout: CssLayoutConfig,
    /// Show other templates in turn, with this panel's bindings or layout.
    /// Off (and not written) by default.
    #[serde(default, skip_serializing_if = "CssCycleConfig::is_default")]
    pub cycle: CssCycleConfig,
}

/// Applied to a CSS Template displayer as a config key, this moves a
/// cycling panel to its next theme (the panel menu's Next Theme). It is a
/// command: nothing is stored.
pub const CSS_CYCLE_NEXT_KEY: &str = "css_cycle_next";

/// The shortest time a theme stays up: loading a page blanks the panel for
/// a moment, so anything faster would show mostly blanks.
pub const CSS_CYCLE_MIN_SECS: u32 = 5;

/// One file of a theme cycle's own list.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CssCycleEntry {
    /// A template (`.html`) or a stylesheet (`.css`); the file of the same
    /// name with the other extension beside it is loaded with it.
    pub path: PathBuf,
    /// How long it stays up; `None` takes the cycle's interval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<u32>,
}

/// A theme as it is loaded: the files, and how long it stays up.
#[derive(Debug, Clone, PartialEq)]
pub struct CssCycleTheme {
    /// `None` keeps the panel's own template and changes only the stylesheet.
    pub html: Option<PathBuf>,
    pub css: Option<PathBuf>,
    pub seconds: u32,
}

impl CssCycleTheme {
    /// The file that names the theme (`aero_panel.html`).
    pub fn file(&self) -> &std::path::Path {
        self.html
            .as_deref()
            .or(self.css.as_deref())
            .unwrap_or(std::path::Path::new(""))
    }

    pub fn same_files(&self, other: &Self) -> bool {
        self.html == other.html && self.css == other.css
    }
}

/// Showing several templates in turn. The panel's own template (the
/// Template tab) is the default: it is what a panel shows when the cycle is
/// off or has nothing to show, and where the cycle starts when it is part
/// of the sequence and no other start is chosen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CssCycleConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Every template of `directory`, by name (true), or `entries` in
    /// their order (false).
    #[serde(default)]
    pub whole_directory: bool,
    #[serde(default, skip_serializing_if = "is_empty_path")]
    pub directory: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<CssCycleEntry>,
    /// Seconds a theme stays up unless its entry says otherwise.
    #[serde(default = "default_cycle_interval")]
    pub interval_secs: u32,
    /// The file of the theme shown first; `None` starts at the panel's own
    /// template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<PathBuf>,
    /// Change only when asked to (the panel menu's Next Theme), never by
    /// the clock.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub manual: bool,
    /// How one theme makes way for the next.
    #[serde(default, skip_serializing_if = "CssCycleTransition::is_default")]
    pub transition: CssCycleTransition,
    /// How long that takes, in milliseconds.
    #[serde(default = "default_transition_ms")]
    pub transition_ms: u32,
}

/// How the theme on show leaves. The next theme is already live underneath:
/// each of these moves a picture of the old one out of the way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CssCycleTransition {
    /// The page is simply reloaded (it is blank for a moment).
    None,
    #[default]
    Fade,
    SlideLeft,
    SlideRight,
    SlideUp,
    SlideDown,
    /// Wiped away from the left edge to the right.
    WipeRight,
    /// Wiped away from the top down.
    WipeDown,
    /// A circle opens from the centre.
    Iris,
    /// Horizontal strips close like a blind.
    Blinds,
    /// Grows and fades.
    Zoom,
    /// A different one of the above each time.
    Random,
}

impl CssCycleTransition {
    /// Every choice with its name, in the order the dialog lists them.
    pub const ALL: [(Self, &'static str); 12] = [
        (Self::None, "None (reload)"),
        (Self::Fade, "Fade"),
        (Self::SlideLeft, "Slide away to the left"),
        (Self::SlideRight, "Slide away to the right"),
        (Self::SlideUp, "Slide away upwards"),
        (Self::SlideDown, "Slide away downwards"),
        (Self::WipeRight, "Wipe from the left"),
        (Self::WipeDown, "Wipe from the top"),
        (Self::Iris, "Iris (circle from the centre)"),
        (Self::Blinds, "Blinds"),
        (Self::Zoom, "Zoom and fade"),
        (Self::Random, "A different one each time"),
    ];

    /// The effects `Random` chooses from.
    pub const EFFECTS: [Self; 10] = [
        Self::Fade,
        Self::SlideLeft,
        Self::SlideRight,
        Self::SlideUp,
        Self::SlideDown,
        Self::WipeRight,
        Self::WipeDown,
        Self::Iris,
        Self::Blinds,
        Self::Zoom,
    ];

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The effect to play: `Random` picks by `seed`, `None` plays nothing.
    pub fn effect(self, seed: usize) -> Option<Self> {
        match self {
            Self::None => None,
            Self::Random => Some(Self::EFFECTS[seed % Self::EFFECTS.len()]),
            effect => Some(effect),
        }
    }
}

fn default_transition_ms() -> u32 {
    700
}

fn is_empty_path(path: &std::path::Path) -> bool {
    path.as_os_str().is_empty()
}

fn default_cycle_interval() -> u32 {
    60
}

impl Default for CssCycleConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            whole_directory: false,
            directory: PathBuf::new(),
            entries: Vec::new(),
            interval_secs: default_cycle_interval(),
            start: None,
            manual: false,
            transition: CssCycleTransition::default(),
            transition_ms: default_transition_ms(),
        }
    }
}

fn has_extension(path: &std::path::Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| extensions.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// Whether a cycle can show `path`: a template or a stylesheet.
pub fn is_theme_file(path: &std::path::Path) -> bool {
    has_extension(path, &["html", "htm", "css"])
}

/// The files loaded for one theme file: a template with the stylesheet of
/// the same name beside it, a stylesheet with its template. A stylesheet
/// on its own restyles the panel's own template (`html` is `None`).
/// `None` when the file is missing or neither kind.
pub fn theme_files(path: &std::path::Path) -> Option<(Option<PathBuf>, Option<PathBuf>)> {
    if !path.is_file() {
        return None;
    }
    let beside = |extensions: &[&str]| {
        extensions
            .iter()
            .map(|e| path.with_extension(e))
            .find(|p| p.is_file())
    };
    if has_extension(path, &["css"]) {
        Some((beside(&["html", "htm"]), Some(path.to_path_buf())))
    } else if has_extension(path, &["html", "htm"]) {
        Some((Some(path.to_path_buf()), beside(&["css"])))
    } else {
        None
    }
}

impl CssCycleConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Whether `other` shows the same themes in the same order from the
    /// same start: a change of timing or transition is not a new cycle.
    pub fn same_sequence(&self, other: &Self) -> bool {
        self.enabled == other.enabled
            && self.whole_directory == other.whole_directory
            && self.directory == other.directory
            && self.start == other.start
            && self.entries.len() == other.entries.len()
            && self
                .entries
                .iter()
                .zip(&other.entries)
                .all(|(a, b)| a.path == b.path)
    }

    /// The transition's length, kept to something that can be seen and
    /// does not hold the panel up.
    pub fn transition_time(&self) -> u32 {
        self.transition_ms.clamp(100, 5000)
    }

    /// The interval, never under the minimum.
    pub fn interval(&self) -> u32 {
        self.interval_secs.max(CSS_CYCLE_MIN_SECS)
    }

    /// The themes in the order they are shown, read from the disk: files
    /// that are missing are left out, and a template and its stylesheet are
    /// one theme however they were listed.
    pub fn sequence(&self) -> Vec<CssCycleTheme> {
        let listed: Vec<(PathBuf, Option<u32>)> = if self.whole_directory {
            let mut files: Vec<PathBuf> = std::fs::read_dir(&self.directory)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| is_theme_file(path))
                .collect();
            files.sort();
            files.into_iter().map(|path| (path, None)).collect()
        } else {
            self.entries
                .iter()
                .map(|e| (e.path.clone(), e.seconds))
                .collect()
        };
        let mut themes: Vec<CssCycleTheme> = Vec::new();
        for (path, seconds) in listed {
            let Some((html, css)) = theme_files(&path) else {
                continue;
            };
            let theme = CssCycleTheme {
                html,
                css,
                seconds: seconds.unwrap_or(self.interval_secs).max(CSS_CYCLE_MIN_SECS),
            };
            if !themes.iter().any(|t| t.same_files(&theme)) {
                themes.push(theme);
            }
        }
        themes
    }

    /// Where the cycle starts: the chosen start, else the panel's own
    /// template when the sequence has it. `None` shows the panel's own
    /// template first and enters the sequence at its beginning.
    pub fn start_index(
        &self,
        sequence: &[CssCycleTheme],
        own_html: &std::path::Path,
    ) -> Option<usize> {
        let at = |file: &std::path::Path| {
            sequence
                .iter()
                .position(|t| t.html.as_deref() == Some(file) || t.css.as_deref() == Some(file))
        };
        self.start
            .as_deref()
            .and_then(at)
            .or_else(|| at(own_html))
    }
}

/// The theme that follows `current` (`None`: the panel's own template is up
/// and is not part of the sequence). `None` when there is nothing to show.
///
/// This is the cycle's policy in one place: in order, round and round; a
/// theme that has left the sequence (its file was deleted, the list was
/// edited) is followed by the first one.
pub fn next_theme(sequence: &[CssCycleTheme], current: Option<&CssCycleTheme>) -> Option<usize> {
    if sequence.is_empty() {
        return None;
    }
    let position = current.and_then(|c| sequence.iter().position(|t| t.same_files(c)));
    Some(position.map_or(0, |i| (i + 1) % sequence.len()))
}

/// How one group of a custom layout is presented.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CssGroupLayout {
    /// The group's heading; empty shows `Group N`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// Which of the template's group prototypes draws it; empty follows the
    /// group's first widget.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub style: String,
}

/// The widget one slot is shown with.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CssWidgetChoice {
    /// The prototype's kind (`dial`, `bar`).
    #[serde(default)]
    pub kind: String,
    /// `large`, `medium` or `small`; empty takes the kind's first size.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub size: String,
    /// One of the colours the widget offers; empty lets the template's
    /// colours take turns through the group.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub color: String,
    /// Where it sits in its group, as `(column, row)` of the group's grid of
    /// square cells (a small widget takes 1x1, a medium 2x2, a large 4x4).
    /// `None` is placed in the first free spot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pos: Option<(u32, u32)>,
    /// The block of cells it takes, as `(columns, rows)`, when that is not
    /// the square its size stands for (a bar at 4x1). `None` takes the
    /// size's square.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<(u32, u32)>,
    /// Further slots this widget draws as traces of its own (a graph with
    /// download and upload): `{{field@2}}` in its markup is the first of
    /// them, `@3` the next. A slot listed here is not drawn on its own.
    /// Only a prototype that declares `data-rg-traces` takes any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub with: Vec<String>,
}

/// A custom-layout group shows at most this many widgets.
pub const CSS_LAYOUT_MAX_ITEMS: usize = 6;

/// A custom layout: which widget prototype of the template shows each slot
/// of the panel's combination source.
///
/// The source's `groups[]` owns the structure. `item_counts` is a cache of
/// it, written by `DisplayerConfig::sync_group_structure`; `groups` is kept
/// parallel to it and `widgets` is keyed by slot name (`group1_2`), so both
/// follow a reorder.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CssLayoutConfig {
    /// Build the page's groups from this layout instead of the template's own.
    #[serde(default)]
    pub custom: bool,
    #[serde(default)]
    pub groups: Vec<CssGroupLayout>,
    /// Slot name -> widget. A slot without an entry (or naming a kind the
    /// template lacks) gets the template's first widget.
    #[serde(default)]
    pub widgets: std::collections::BTreeMap<String, CssWidgetChoice>,
    #[serde(default)]
    pub item_counts: Vec<u32>,
    /// Each group's size weight: a cache of the source's `groups[]`, like
    /// `item_counts`. Empty while every group weighs the same.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weights: Vec<f64>,
}

impl CssLayoutConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Adopt the source's structure: one entry per group, widgets only for
    /// slots that exist.
    pub fn sync(&mut self, item_counts: Vec<u32>) {
        if !self.custom && self.is_default() {
            return; // never touched: stays unwritten
        }
        self.groups
            .resize(item_counts.len(), CssGroupLayout::default());
        let exists = |slot: &str| {
            parse_slot(slot)
                .is_some_and(|(g, i)| item_counts.get(g).is_some_and(|n| i < *n as usize))
        };
        self.widgets.retain(|slot, _| exists(slot));
        for widget in self.widgets.values_mut() {
            widget.with.retain(|slot| exists(slot));
        }
        self.item_counts = item_counts;
    }

    /// Adopt the source's group weights; equal weights are not written.
    pub fn sync_weights(&mut self, weights: Vec<f64>) {
        if !self.custom && self.is_default() {
            return;
        }
        let even = weights.windows(2).all(|w| (w[0] - w[1]).abs() < 1e-9);
        self.weights = if even { Vec::new() } else { weights };
    }

    /// A group's weight, 1 when the weights are all the same.
    pub fn weight(&self, group: usize) -> f64 {
        self.weights
            .get(group)
            .copied()
            .filter(|w| *w > 0.0)
            .unwrap_or(1.0)
    }

    pub fn swap_groups(&mut self, a: usize, b: usize) {
        use crate::combo::reorder::remap_group_swap;
        if a < self.weights.len() && b < self.weights.len() {
            self.weights.swap(a, b);
        }
        if a < self.groups.len() && b < self.groups.len() {
            self.groups.swap(a, b);
        }
        if a < self.item_counts.len() && b < self.item_counts.len() {
            self.item_counts.swap(a, b);
        }
        self.widgets = std::mem::take(&mut self.widgets)
            .into_iter()
            .map(|(slot, mut w)| {
                for other in &mut w.with {
                    *other = remap_group_swap(other, a + 1, b + 1);
                }
                (remap_group_swap(&slot, a + 1, b + 1), w)
            })
            .collect();
    }

    pub fn swap_items(&mut self, group: usize, i: usize, j: usize) {
        use crate::combo::reorder::remap_item_swap;
        self.widgets = std::mem::take(&mut self.widgets)
            .into_iter()
            .map(|(slot, mut w)| {
                for other in &mut w.with {
                    *other = remap_item_swap(other, group + 1, i + 1, j + 1);
                }
                (remap_item_swap(&slot, group + 1, i + 1, j + 1), w)
            })
            .collect();
    }

    /// The widget whose graph `slot` is drawn in, if another widget traces
    /// it (`CssWidgetChoice::with`).
    pub fn traced_by(&self, slot: &str) -> Option<&str> {
        self.widgets
            .iter()
            .find(|(host, w)| host.as_str() != slot && w.with.iter().any(|s| s == slot))
            .map(|(host, _)| host.as_str())
    }
}

fn default_hot_reload() -> bool {
    true
}

fn default_background_color() -> [f64; 4] {
    [0.0, 0.0, 0.0, 0.0] // Transparent
}

fn default_animation_enabled() -> bool {
    true
}

fn default_animation_speed() -> f64 {
    1.0
}

impl Default for CssTemplateDisplayConfig {
    fn default() -> Self {
        Self {
            html_path: PathBuf::new(),
            css_path: None,
            mappings: Vec::new(),
            hot_reload: default_hot_reload(),
            background_color: default_background_color(),
            animation_enabled: default_animation_enabled(),
            animation_speed: default_animation_speed(),
            embedded_html: None,
            embedded_css: None,
            options: std::collections::BTreeMap::new(),
            layout: CssLayoutConfig::default(),
            cycle: CssCycleConfig::default(),
        }
    }
}

/// `group2_3` as zero-based `(1, 2)`.
pub fn parse_slot(slot: &str) -> Option<(usize, usize)> {
    let (g, m) = slot.strip_prefix("group")?.split_once('_')?;
    let (g, m): (usize, usize) = (g.parse().ok()?, m.parse().ok()?);
    (g > 0 && m > 0).then(|| (g - 1, m - 1))
}

#[cfg(test)]
mod cycle_tests {
    use super::*;

    fn dir(name: &str, files: &[&str]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rg-sens-cycle-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for file in files {
            std::fs::write(dir.join(file), "x").unwrap();
        }
        dir
    }

    #[test]
    fn a_folder_is_shown_by_name_with_each_stylesheet_beside_its_template() {
        let d = dir("folder", &["b.html", "b.css", "a.html", "c.css", "notes.txt"]);
        let cycle = CssCycleConfig {
            enabled: true,
            whole_directory: true,
            directory: d.clone(),
            interval_secs: 30,
            ..Default::default()
        };
        let seq = cycle.sequence();
        let files: Vec<_> = seq.iter().map(|t| (t.html.clone(), t.css.clone())).collect();
        assert_eq!(
            files,
            vec![
                (Some(d.join("a.html")), None),
                (Some(d.join("b.html")), Some(d.join("b.css"))),
                // a stylesheet on its own restyles the panel's template
                (None, Some(d.join("c.css"))),
            ]
        );
        assert!(seq.iter().all(|t| t.seconds == 30));
        // the panel's own template is where it starts
        assert_eq!(cycle.start_index(&seq, &d.join("b.html")), Some(1));
        assert_eq!(cycle.start_index(&seq, &d.join("other.html")), None);
        let chosen = CssCycleConfig {
            start: Some(d.join("c.css")),
            ..cycle
        };
        assert_eq!(chosen.start_index(&seq, &d.join("b.html")), Some(2));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_list_keeps_its_order_and_timings_and_drops_missing_files() {
        let d = dir("list", &["one.html", "two.html", "two.css"]);
        let entry = |file: &str, seconds| CssCycleEntry {
            path: d.join(file),
            seconds,
        };
        let cycle = CssCycleConfig {
            enabled: true,
            entries: vec![
                entry("two.css", Some(120)),
                entry("gone.html", None),
                entry("one.html", Some(1)),
                entry("two.html", None), // the same theme as two.css
            ],
            interval_secs: 45,
            ..Default::default()
        };
        let seq = cycle.sequence();
        assert_eq!(seq.len(), 2);
        assert_eq!(seq[0].html, Some(d.join("two.html")));
        assert_eq!(seq[0].seconds, 120);
        assert_eq!(seq[1].seconds, CSS_CYCLE_MIN_SECS, "never faster than the minimum");

        assert_eq!(next_theme(&seq, None), Some(0));
        assert_eq!(next_theme(&seq, Some(&seq[0])), Some(1));
        assert_eq!(next_theme(&seq, Some(&seq[1])), Some(0), "round again");
        let gone = CssCycleTheme {
            html: Some(d.join("gone.html")),
            css: None,
            seconds: 5,
        };
        assert_eq!(next_theme(&seq, Some(&gone)), Some(0));
        assert_eq!(next_theme(&[], None), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn timing_and_transition_do_not_make_a_new_cycle() {
        let cycle = CssCycleConfig {
            enabled: true,
            entries: vec![CssCycleEntry {
                path: PathBuf::from("/a.html"),
                seconds: None,
            }],
            ..Default::default()
        };
        let mut retimed = cycle.clone();
        retimed.interval_secs = 10;
        retimed.manual = true;
        retimed.transition = CssCycleTransition::Iris;
        retimed.entries[0].seconds = Some(30);
        assert!(cycle.same_sequence(&retimed));
        let mut other = cycle.clone();
        other.entries[0].path = PathBuf::from("/b.html");
        assert!(!cycle.same_sequence(&other));

        // a 0.9.25 config has no transition: it fades
        let old: CssCycleConfig = serde_json::from_str(r#"{"enabled": true}"#).unwrap();
        assert_eq!(old.transition, CssCycleTransition::Fade);
        assert_eq!(old.transition_ms, 700);
        assert_eq!(CssCycleTransition::None.effect(3), None);
        assert_eq!(CssCycleTransition::Iris.effect(3), Some(CssCycleTransition::Iris));
        for seed in 0..40 {
            let effect = CssCycleTransition::Random.effect(seed).unwrap();
            assert!(CssCycleTransition::EFFECTS.contains(&effect));
        }
        assert_eq!(
            serde_json::to_value(CssCycleTransition::SlideLeft).unwrap(),
            "slide_left"
        );
    }

    #[test]
    fn a_cycle_that_is_off_is_not_written() {
        let config = CssTemplateDisplayConfig::default();
        let json = serde_json::to_value(&config).unwrap();
        assert!(json.get("cycle").is_none());
        let back: CssTemplateDisplayConfig = serde_json::from_value(json).unwrap();
        assert_eq!(back.cycle, CssCycleConfig::default());
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn weights_are_cached_only_when_they_differ() {
        let mut config = CssLayoutConfig {
            custom: true,
            ..Default::default()
        };
        config.sync_weights(vec![1.0, 1.0]);
        assert!(config.weights.is_empty());
        assert_eq!(config.weight(1), 1.0);
        config.sync_weights(vec![1.0, 2.5]);
        assert_eq!(config.weight(1), 2.5);
        config.swap_groups(0, 1);
        assert_eq!(config.weights, vec![2.5, 1.0]);
        // an untouched layout stays unwritten
        let mut untouched = CssLayoutConfig::default();
        untouched.sync_weights(vec![1.0, 3.0]);
        assert!(untouched.is_default());
    }

    fn layout() -> CssLayoutConfig {
        let widget = |kind: &str| CssWidgetChoice {
            kind: kind.to_string(),
            ..Default::default()
        };
        CssLayoutConfig {
            custom: true,
            groups: vec![
                CssGroupLayout {
                    title: "one".into(),
                    ..Default::default()
                },
                CssGroupLayout {
                    title: "two".into(),
                    ..Default::default()
                },
            ],
            widgets: [
                ("group1_1".to_string(), widget("clock")),
                ("group2_1".to_string(), widget("dial")),
                ("group2_2".to_string(), widget("bar")),
            ]
            .into(),
            item_counts: vec![1, 2],
            weights: Vec::new(),
        }
    }

    #[test]
    fn an_untouched_layout_is_not_written() {
        let mut config = CssTemplateDisplayConfig::default();
        config.layout.sync(vec![2, 3]);
        let json = serde_json::to_value(&config).unwrap();
        assert!(json.get("layout").is_none());
    }

    #[test]
    fn the_layout_follows_the_source_structure_and_reorders() {
        let mut l = layout();
        l.swap_groups(0, 1);
        assert_eq!(l.groups[0].title, "two");
        assert_eq!(l.item_counts, vec![2, 1]);
        assert_eq!(l.widgets["group1_2"].kind, "bar");
        assert_eq!(l.widgets["group2_1"].kind, "clock");
        l.swap_items(0, 0, 1);
        assert_eq!(l.widgets["group1_1"].kind, "bar");
        // the first group loses an item, a third group appears
        l.sync(vec![1, 1, 1]);
        assert_eq!(l.groups.len(), 3);
        assert!(!l.widgets.contains_key("group1_2"));
        assert!(l.widgets.contains_key("group2_1"));
    }
}
