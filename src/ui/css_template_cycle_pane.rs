//! The CSS Template editor's Cycle tab: other templates shown in turn with
//! this panel's bindings or layout (`CssTemplateDisplayConfig::cycle`).

use gtk4::prelude::*;
use gtk4::{
    Box as GtkBox, Button, CheckButton, DropDown, Entry, FileDialog, Label, Orientation,
    ScrolledWindow, SpinButton, StringList,
};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::ui::css_template_display::{
    is_theme_file, theme_files, CssCycleEntry, CssCycleTransition, CssTemplateDisplayConfig,
    CSS_CYCLE_MIN_SECS,
};
use crate::ui::widget_builder::{create_page_container, create_section_header};

type ChangeHook = Rc<RefCell<Option<Box<dyn Fn()>>>>;

const MODE_FOLDER: u32 = 0;
const MODE_LIST: u32 = 1;

pub(crate) struct CyclePane {
    pub page: GtkBox,
    config: Rc<RefCell<CssTemplateDisplayConfig>>,
    on_change: ChangeHook,
    /// Set while the controls are filled in from a config.
    loading: Cell<bool>,
    enabled: CheckButton,
    settings: GtkBox,
    mode: DropDown,
    folder_row: GtkBox,
    folder: Entry,
    list_box: GtkBox,
    rows: GtkBox,
    timed: CheckButton,
    interval: SpinButton,
    transition: DropDown,
    transition_ms: SpinButton,
    start: DropDown,
    /// The file behind each row of `start` after its first ("this panel's
    /// template").
    start_files: RefCell<Vec<PathBuf>>,
    /// Set while the `start` dropdown's own handler runs.
    picking_start: Cell<bool>,
    summary: Label,
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn window_of(widget: &impl IsA<gtk4::Widget>) -> Option<gtk4::Window> {
    widget.root().and_downcast::<gtk4::Window>()
}

impl CyclePane {
    pub fn new(config: Rc<RefCell<CssTemplateDisplayConfig>>, on_change: ChangeHook) -> Rc<Self> {
        let page = create_page_container();
        page.append(&create_section_header("Theme Cycle"));

        let enabled = CheckButton::with_label("Show other templates in turn");
        page.append(&enabled);

        let settings = GtkBox::new(Orientation::Vertical, 6);
        page.append(&settings);

        let mode = DropDown::new(
            Some(StringList::new(&[
                "Every template in a folder",
                "The files I choose, in my order",
            ])),
            None::<gtk4::Expression>,
        );
        mode.set_halign(gtk4::Align::Start);
        settings.append(&mode);

        let folder_row = GtkBox::new(Orientation::Horizontal, 6);
        let folder = Entry::new();
        folder.set_hexpand(true);
        folder.set_placeholder_text(Some("Folder of templates..."));
        let folder_browse = Button::with_label("Browse...");
        folder_row.append(&folder);
        folder_row.append(&folder_browse);
        settings.append(&folder_row);

        let list_box = GtkBox::new(Orientation::Vertical, 6);
        let rows = GtkBox::new(Orientation::Vertical, 2);
        let caption = Label::new(Some("Seconds each one stays up (0: the interval below)"));
        caption.set_xalign(1.0);
        caption.add_css_class("dim-label");
        list_box.append(&caption);
        let scroller = ScrolledWindow::new();
        scroller.set_min_content_height(160);
        scroller.set_vexpand(true);
        scroller.set_child(Some(&rows));
        list_box.append(&scroller);
        let add_row = GtkBox::new(Orientation::Horizontal, 6);
        let add_files = Button::with_label("Add Files...");
        let add_folder = Button::with_label("Add a Folder's Templates...");
        add_row.append(&add_files);
        add_row.append(&add_folder);
        list_box.append(&add_row);
        settings.append(&list_box);

        let interval_row = GtkBox::new(Orientation::Horizontal, 6);
        let timed = CheckButton::with_label("Change by itself every");
        timed.set_tooltip_text(Some(
            "Off: the theme changes only with Next Theme in the panel's menu \
             (right-click the panel), which is there either way.",
        ));
        interval_row.append(&timed);
        let interval = SpinButton::with_range(CSS_CYCLE_MIN_SECS as f64, 86_400.0, 5.0);
        interval_row.append(&interval);
        interval_row.append(&Label::new(Some("seconds")));
        settings.append(&interval_row);

        let transition_row = GtkBox::new(Orientation::Horizontal, 6);
        transition_row.append(&Label::new(Some("Transition")));
        let names: Vec<&str> = CssCycleTransition::ALL
            .iter()
            .map(|(_, name)| *name)
            .collect();
        let transition = DropDown::new(Some(StringList::new(&names)), None::<gtk4::Expression>);
        transition.set_tooltip_text(Some(
            "How the theme on show leaves. The next one is already live underneath.",
        ));
        transition_row.append(&transition);
        transition_row.append(&Label::new(Some("taking")));
        let transition_ms = SpinButton::with_range(100.0, 5000.0, 100.0);
        transition_row.append(&transition_ms);
        transition_row.append(&Label::new(Some("ms")));
        settings.append(&transition_row);

        let start_row = GtkBox::new(Orientation::Horizontal, 6);
        start_row.append(&Label::new(Some("Start with")));
        let start = DropDown::new(Some(StringList::new(&[])), None::<gtk4::Expression>);
        start_row.append(&start);
        settings.append(&start_row);

        let summary = Label::new(None);
        summary.set_xalign(0.0);
        summary.set_wrap(true);
        summary.add_css_class("dim-label");
        settings.append(&summary);

        let help = Label::new(Some(
            "Each template is shown with this panel's bindings, or with your own \
             layout when that is on, and its options where it declares the same ones. \
             A template is loaded with the stylesheet of the same name beside it; a \
             stylesheet on its own restyles this panel's template. The template on \
             the Template tab is what the panel shows when the cycle is off. \
             Next Theme in the panel's menu moves on at any time.",
        ));
        help.set_wrap(true);
        help.set_xalign(0.0);
        help.add_css_class("dim-label");
        help.set_margin_top(12);
        page.append(&help);

        let this = Rc::new(Self {
            page,
            config,
            on_change,
            loading: Cell::new(false),
            enabled,
            settings,
            mode,
            folder_row,
            folder,
            list_box,
            rows,
            timed,
            interval,
            transition,
            transition_ms,
            start,
            start_files: RefCell::new(Vec::new()),
            picking_start: Cell::new(false),
            summary,
        });

        let weak = Rc::downgrade(&this);
        this.enabled.connect_toggled(move |check| {
            let Some(this) = weak.upgrade() else { return };
            this.edit(|cycle| cycle.enabled = check.is_active());
        });
        let weak = Rc::downgrade(&this);
        this.mode.connect_selected_notify(move |mode| {
            let Some(this) = weak.upgrade() else { return };
            this.edit(|cycle| cycle.whole_directory = mode.selected() == MODE_FOLDER);
        });
        let weak = Rc::downgrade(&this);
        this.folder.connect_changed(move |entry| {
            let Some(this) = weak.upgrade() else { return };
            this.edit(|cycle| cycle.directory = PathBuf::from(entry.text().as_str()));
        });
        let weak = Rc::downgrade(&this);
        this.timed.connect_toggled(move |check| {
            let Some(this) = weak.upgrade() else { return };
            this.edit(|cycle| cycle.manual = !check.is_active());
        });
        let weak = Rc::downgrade(&this);
        this.transition.connect_selected_notify(move |dropdown| {
            let Some(this) = weak.upgrade() else { return };
            if let Some((kind, _)) = CssCycleTransition::ALL.get(dropdown.selected() as usize) {
                this.edit(|cycle| cycle.transition = *kind);
            }
        });
        let weak = Rc::downgrade(&this);
        this.transition_ms.connect_value_changed(move |spin| {
            let Some(this) = weak.upgrade() else { return };
            this.edit(|cycle| cycle.transition_ms = spin.value() as u32);
        });
        let weak = Rc::downgrade(&this);
        this.interval.connect_value_changed(move |spin| {
            let Some(this) = weak.upgrade() else { return };
            this.edit(|cycle| cycle.interval_secs = spin.value() as u32);
        });
        let weak = Rc::downgrade(&this);
        this.start.connect_selected_notify(move |start| {
            let Some(this) = weak.upgrade() else { return };
            let file = (start.selected() as usize)
                .checked_sub(1)
                .and_then(|i| this.start_files.borrow().get(i).cloned());
            this.picking_start.set(true);
            this.edit(|cycle| cycle.start = file);
            this.picking_start.set(false);
        });

        let weak = Rc::downgrade(&this);
        folder_browse.connect_clicked(move |btn| {
            let (Some(this), Some(window)) = (weak.upgrade(), window_of(btn)) else {
                return;
            };
            gtk4::glib::MainContext::default().spawn_local(async move {
                if let Some(dir) = this
                    .pick_folder(&window, "Select a Folder of Templates")
                    .await
                {
                    // the entry's handler stores it
                    this.folder.set_text(&dir.to_string_lossy());
                }
            });
        });
        let weak = Rc::downgrade(&this);
        add_folder.connect_clicked(move |btn| {
            let (Some(this), Some(window)) = (weak.upgrade(), window_of(btn)) else {
                return;
            };
            gtk4::glib::MainContext::default().spawn_local(async move {
                if let Some(dir) = this.pick_folder(&window, "Add a Folder's Templates").await {
                    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
                        .into_iter()
                        .flatten()
                        .flatten()
                        .map(|entry| entry.path())
                        .collect();
                    files.sort();
                    this.add_files(files);
                }
            });
        });
        let weak = Rc::downgrade(&this);
        add_files.connect_clicked(move |btn| {
            let (Some(this), Some(window)) = (weak.upgrade(), window_of(btn)) else {
                return;
            };
            gtk4::glib::MainContext::default().spawn_local(async move {
                let filters = gtk4::gio::ListStore::new::<gtk4::FileFilter>();
                let filter = gtk4::FileFilter::new();
                filter.set_name(Some("Templates and stylesheets"));
                for pattern in ["*.html", "*.htm", "*.css"] {
                    filter.add_pattern(pattern);
                }
                filters.append(&filter);
                let dialog = FileDialog::builder()
                    .title("Add Templates to the Cycle")
                    .modal(true)
                    .filters(&filters)
                    .build();
                if let Some(folder) = this.initial_folder() {
                    dialog.set_initial_folder(Some(&gtk4::gio::File::for_path(folder)));
                }
                if let Ok(chosen) = dialog.open_multiple_future(Some(&window)).await {
                    let files = (0..chosen.n_items())
                        .filter_map(|i| chosen.item(i).and_downcast::<gtk4::gio::File>())
                        .filter_map(|file| file.path())
                        .collect();
                    this.add_files(files);
                }
            });
        });

        this.refresh();
        this
    }

    /// Fill the controls in from the config (the dialog loaded a panel).
    pub fn load(self: &Rc<Self>) {
        self.loading.set(true);
        let cycle = self.config.borrow().cycle.clone();
        self.enabled.set_active(cycle.enabled);
        self.mode.set_selected(if cycle.whole_directory {
            MODE_FOLDER
        } else {
            MODE_LIST
        });
        self.folder.set_text(&cycle.directory.to_string_lossy());
        self.interval.set_value(cycle.interval() as f64);
        self.timed.set_active(!cycle.manual);
        let kind = CssCycleTransition::ALL
            .iter()
            .position(|(kind, _)| *kind == cycle.transition)
            .unwrap_or(0);
        self.transition.set_selected(kind as u32);
        self.transition_ms.set_value(cycle.transition_time() as f64);
        self.loading.set(false);
        self.rebuild_rows();
        self.refresh();
    }

    /// Change the cycle from a control, then tell the dialog.
    fn edit(&self, change: impl FnOnce(&mut crate::ui::css_template_display::CssCycleConfig)) {
        if self.loading.get() {
            return;
        }
        change(&mut self.config.borrow_mut().cycle);
        self.refresh();
        if let Some(cb) = self.on_change.borrow().as_ref() {
            cb();
        }
    }

    /// What follows from the config: which controls show, the themes the
    /// cycle can start with, and how many there are.
    fn refresh(&self) {
        let (cycle, own) = {
            let config = self.config.borrow();
            (config.cycle.clone(), config.html_path.clone())
        };
        self.settings.set_sensitive(cycle.enabled);
        self.interval.set_sensitive(!cycle.manual);
        self.transition_ms
            .set_sensitive(cycle.transition != CssCycleTransition::None);
        self.folder_row.set_visible(cycle.whole_directory);
        self.list_box.set_visible(!cycle.whole_directory);

        let sequence = cycle.sequence();
        let files: Vec<PathBuf> = sequence.iter().map(|t| t.file().to_path_buf()).collect();
        let mut names = vec!["This panel's template".to_string()];
        names.extend(files.iter().map(|f| file_name(f)));
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let selected = cycle
            .start
            .as_ref()
            .and_then(|start| {
                sequence
                    .iter()
                    .position(|t| t.html.as_ref() == Some(start) || t.css.as_ref() == Some(start))
            })
            .map_or(0, |i| i + 1);
        // Never from the dropdown's own selection handler: replacing its
        // model there does not return. A pick cannot change the list, so
        // nothing is lost by leaving it until the next refresh.
        let was_loading = self.loading.replace(true);
        if !self.picking_start.get() {
            if *self.start_files.borrow() != files
                || self.start.model().is_none_or(|m| m.n_items() == 0)
            {
                self.start.set_model(Some(&StringList::new(&names)));
                *self.start_files.borrow_mut() = files;
            }
            if self.start.selected() != selected as u32 {
                self.start.set_selected(selected as u32);
            }
        }
        self.loading.set(was_loading);

        let own_in_cycle = cycle.start_index(&sequence, &own).is_some();
        self.summary.set_text(&match sequence.len() {
            0 if cycle.whole_directory => {
                "No templates in that folder: the panel keeps its own.".to_string()
            }
            0 => "No templates chosen yet: the panel keeps its own.".to_string(),
            n if own_in_cycle || cycle.start.is_some() => format!("{n} themes in the cycle."),
            n => format!(
                "{n} themes in the cycle. This panel's template is not one of them: \
                 it is shown first, once."
            ),
        });
    }

    fn initial_folder(&self) -> Option<PathBuf> {
        let config = self.config.borrow();
        let dir = &config.cycle.directory;
        if dir.is_dir() {
            return Some(dir.clone());
        }
        let last = config.cycle.entries.last().map(|e| e.path.as_path());
        crate::ui::css_template_config_widget::picker_folder(&[
            last,
            Some(config.html_path.as_path()),
        ])
    }

    async fn pick_folder(&self, window: &gtk4::Window, title: &str) -> Option<PathBuf> {
        let dialog = FileDialog::builder().title(title).modal(true).build();
        if let Some(folder) = self.initial_folder() {
            dialog.set_initial_folder(Some(&gtk4::gio::File::for_path(folder)));
        }
        dialog.select_folder_future(Some(window)).await.ok()?.path()
    }

    /// Append the theme files among `files`, leaving out a theme the list
    /// already has (a template and its stylesheet are one theme).
    fn add_files(self: &Rc<Self>, files: Vec<PathBuf>) {
        {
            let mut config = self.config.borrow_mut();
            let mut have: Vec<_> = config
                .cycle
                .entries
                .iter()
                .filter_map(|e| theme_files(&e.path))
                .collect();
            for path in files.into_iter().filter(|p| is_theme_file(p)) {
                let Some(theme) = theme_files(&path) else {
                    continue;
                };
                if !have.contains(&theme) {
                    have.push(theme);
                    config.cycle.entries.push(CssCycleEntry {
                        path,
                        seconds: None,
                    });
                }
            }
        }
        self.rebuild_rows();
        self.edit(|_| {});
    }

    /// One row per chosen file: its name, its own time, and the buttons
    /// that move or remove it.
    fn rebuild_rows(self: &Rc<Self>) {
        while let Some(child) = self.rows.first_child() {
            self.rows.remove(&child);
        }
        let entries = self.config.borrow().cycle.entries.clone();
        let count = entries.len();
        for (i, entry) in entries.iter().enumerate() {
            let row = GtkBox::new(Orientation::Horizontal, 6);
            let name = Label::new(Some(&file_name(&entry.path)));
            name.set_xalign(0.0);
            name.set_hexpand(true);
            name.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
            name.set_tooltip_text(Some(&entry.path.to_string_lossy()));
            if theme_files(&entry.path).is_none() {
                name.add_css_class("dim-label");
                name.set_text(&format!("{} (missing)", file_name(&entry.path)));
            }
            row.append(&name);

            let seconds = SpinButton::with_range(0.0, 86_400.0, 5.0);
            seconds.set_value(entry.seconds.unwrap_or(0) as f64);
            seconds.set_tooltip_text(Some(&format!(
                "Seconds this one stays up. 0 uses the interval below; \
                 the least is {CSS_CYCLE_MIN_SECS}."
            )));
            let weak = Rc::downgrade(self);
            seconds.connect_value_changed(move |spin| {
                let Some(this) = weak.upgrade() else { return };
                let value = spin.value() as u32;
                this.edit(|cycle| {
                    if let Some(entry) = cycle.entries.get_mut(i) {
                        entry.seconds = (value > 0).then_some(value);
                    }
                });
            });
            row.append(&seconds);

            let button = |icon: &str, tip: &str, usable: bool| {
                let button = Button::from_icon_name(icon);
                button.set_tooltip_text(Some(tip));
                button.set_sensitive(usable);
                row.append(&button);
                button
            };
            let up = button("go-up-symbolic", "Show earlier", i > 0);
            let down = button("go-down-symbolic", "Show later", i + 1 < count);
            let remove = button("list-remove-symbolic", "Take out of the cycle", true);
            let restructure = |button: &Button, change: fn(&mut Vec<CssCycleEntry>, usize)| {
                let weak = Rc::downgrade(self);
                button.connect_clicked(move |_| {
                    let Some(this) = weak.upgrade() else { return };
                    this.edit(|cycle| change(&mut cycle.entries, i));
                    // not from inside this row's own handler
                    let weak = Rc::downgrade(&this);
                    gtk4::glib::idle_add_local_once(move || {
                        if let Some(this) = weak.upgrade() {
                            this.rebuild_rows();
                        }
                    });
                });
            };
            restructure(&up, |entries, i| {
                if i > 0 && i < entries.len() {
                    entries.swap(i, i - 1);
                }
            });
            restructure(&down, |entries, i| {
                if i + 1 < entries.len() {
                    entries.swap(i, i + 1);
                }
            });
            restructure(&remove, |entries, i| {
                if i < entries.len() {
                    entries.remove(i);
                }
            });
            self.rows.append(&row);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pump(ms: u64) {
        let context = gtk4::glib::MainContext::default();
        let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        while std::time::Instant::now() < until {
            context.iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Drives the Cycle tab on a display (see CLAUDE.md gotcha 25 for the
    /// broadway setup); `CYCLE_PNG=<file>` keeps a picture of it.
    #[test]
    #[ignore]
    fn cycle_tab_edits_the_cycle() {
        gtk4::init().expect("a display");
        let examples = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples");
        let config = Rc::new(RefCell::new(CssTemplateDisplayConfig {
            html_path: examples.join("lcars_panel.html"),
            ..Default::default()
        }));
        let changes = Rc::new(Cell::new(0));
        let counted = changes.clone();
        let on_change: ChangeHook = Rc::new(RefCell::new(Some(Box::new(move || {
            counted.set(counted.get() + 1)
        }))));
        let pane = CyclePane::new(config.clone(), on_change);
        let window = gtk4::Window::new();
        window.set_default_size(760, 720);
        window.set_child(Some(&pane.page));
        window.present();

        pane.load();
        assert_eq!(changes.get(), 0, "loading a config is not an edit");
        assert!(!pane.settings.is_sensitive());

        pane.enabled.set_active(true);
        assert!(config.borrow().cycle.enabled);
        // a folder: every example, the panel's own template among them
        pane.mode.set_selected(MODE_FOLDER);
        pane.folder.set_text(&examples.to_string_lossy());
        assert!(config.borrow().cycle.whole_directory);
        assert_eq!(config.borrow().cycle.directory, examples);
        assert!(pane.folder_row.is_visible() && !pane.list_box.is_visible());
        let themes = config.borrow().cycle.sequence().len();
        assert!(themes > 20);
        assert_eq!(
            pane.summary.text(),
            format!("{themes} themes in the cycle.")
        );
        assert_eq!(pane.start_files.borrow().len(), themes);

        // my own files: a template and its stylesheet are one row
        pane.mode.set_selected(MODE_LIST);
        pane.add_files(vec![
            examples.join("aero_panel.html"),
            examples.join("aero_panel.css"),
            examples.join("glass_panel.css"),
            examples.join("Cyberpunk.json"),
        ]);
        let names = |config: &Rc<RefCell<CssTemplateDisplayConfig>>| -> Vec<String> {
            let config = config.borrow();
            config
                .cycle
                .entries
                .iter()
                .map(|e| file_name(&e.path))
                .collect()
        };
        assert_eq!(names(&config), ["aero_panel.html", "glass_panel.css"]);
        assert!(pane.summary.text().contains("not one of them"));

        // a time of its own, a start, and the order
        let row = pane.rows.first_child().unwrap();
        let spin = row
            .first_child()
            .unwrap()
            .next_sibling()
            .and_downcast::<SpinButton>()
            .unwrap();
        spin.set_value(90.0);
        assert_eq!(config.borrow().cycle.entries[0].seconds, Some(90));
        pane.start.set_selected(2);
        assert_eq!(
            config.borrow().cycle.start,
            Some(examples.join("glass_panel.html"))
        );
        pane.interval.set_value(30.0);
        assert_eq!(config.borrow().cycle.interval_secs, 30);
        // the clock off, and another way out
        pane.timed.set_active(false);
        assert!(config.borrow().cycle.manual && !pane.interval.is_sensitive());
        pane.transition.set_selected(8);
        assert_eq!(config.borrow().cycle.transition, CssCycleTransition::Iris);
        pane.transition_ms.set_value(1200.0);
        assert_eq!(config.borrow().cycle.transition_ms, 1200);
        let down = spin
            .next_sibling()
            .unwrap()
            .next_sibling()
            .and_downcast::<Button>()
            .unwrap();
        down.emit_clicked();
        pump(50);
        assert_eq!(names(&config), ["glass_panel.css", "aero_panel.html"]);
        assert_eq!(pane.start.selected(), 1, "the start follows its theme");
        let edits = changes.get();
        assert!(edits > 5);

        // a saved config comes back as it was, without counting as an edit
        let saved = config.borrow().clone();
        *config.borrow_mut() = CssTemplateDisplayConfig::default();
        pane.load();
        *config.borrow_mut() = saved.clone();
        pane.load();
        assert_eq!(config.borrow().cycle, saved.cycle);
        assert_eq!(changes.get(), edits);
        assert_eq!(pane.interval.value(), 30.0);
        assert!(!pane.timed.is_active());
        assert_eq!(pane.transition.selected(), 8);
        assert_eq!(pane.transition_ms.value(), 1200.0);

        if let Ok(path) = std::env::var("CYCLE_PNG") {
            pump(1500);
            let (w, h) = (window.width() as f64, window.height() as f64);
            let paintable = gtk4::WidgetPaintable::new(Some(&window));
            let snapshot = gtk4::Snapshot::new();
            gtk4::gdk::prelude::PaintableExt::snapshot(&paintable, &snapshot, w, h);
            let node = snapshot.to_node().expect("something drawn");
            let renderer = gtk4::prelude::NativeExt::renderer(&window).expect("a renderer");
            renderer
                .render_texture(&node, None)
                .save_to_png(&path)
                .unwrap();
        }
    }
}
