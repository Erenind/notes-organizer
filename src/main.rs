use notes_organizer::{
    DocumentStyle, MergeError, canonical_markdown_path, commit_merge, list_markdown_files,
    move_to_trash, next_markdown_after, open_markdown, save_markdown,
};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use gtk::{
    AlertDialog, Application, ApplicationWindow, Box as GtkBox, Button, CssProvider,
    EventControllerFocus, FileDialog, FileFilter, Label, Orientation, Overlay, PolicyType,
    ScrolledWindow, Separator, TextView, WrapMode,
};

const APPLICATION_ID: &str = "com.notesorganizer.NotesOrganizer";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

impl Side {
    fn pane_label(self) -> &'static str {
        match self {
            Self::Left => "左侧 · 小文件",
            Self::Right => "右侧 · 大文件",
        }
    }
}

struct Pane {
    root: GtkBox,
    file_name: Label,
    pick_button: Button,
    dirty_label: Label,
    quick_box: GtkBox,
    text_view: TextView,
    buffer: gtk::TextBuffer,
    path: RefCell<Option<PathBuf>>,
    style: Cell<DocumentStyle>,
    dirty: Cell<bool>,
    loading: Cell<bool>,
}

impl Pane {
    fn new(side: Side) -> Self {
        let root = GtkBox::new(Orientation::Vertical, 8);
        root.set_hexpand(true);
        root.set_vexpand(true);

        let heading = Label::new(Some(side.pane_label()));
        heading.add_css_class("pane-title");
        heading.set_xalign(0.0);

        let pick_button = Button::with_label("选择文件…");
        pick_button.set_tooltip_text(Some("选择一个 Markdown 文件"));

        let file_name = Label::new(Some("未选择文件"));
        file_name.set_hexpand(true);
        file_name.set_xalign(0.0);
        file_name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);

        let dirty_label = Label::new(Some("未打开"));
        dirty_label.add_css_class("dim-label");

        let file_row = GtkBox::new(Orientation::Horizontal, 8);
        file_row.append(&file_name);
        file_row.append(&dirty_label);
        file_row.append(&pick_button);

        let quick_box = GtkBox::new(Orientation::Horizontal, 6);
        quick_box.set_valign(gtk::Align::Center);
        let quick_scroller = ScrolledWindow::new();
        quick_scroller.set_policy(PolicyType::Automatic, PolicyType::Never);
        quick_scroller.set_propagate_natural_height(false);
        quick_scroller.set_min_content_height(42);
        quick_scroller.set_child(Some(&quick_box));

        let header = GtkBox::new(Orientation::Vertical, 6);
        header.append(&heading);
        header.append(&file_row);
        header.append(&Separator::new(Orientation::Horizontal));
        header.append(&quick_scroller);

        let buffer = gtk::TextBuffer::new(None);
        let text_view = TextView::with_buffer(&buffer);
        text_view.set_wrap_mode(WrapMode::WordChar);
        text_view.set_left_margin(12);
        text_view.set_right_margin(12);
        text_view.set_top_margin(10);
        text_view.set_bottom_margin(10);
        text_view.set_hexpand(true);
        text_view.set_vexpand(true);
        text_view.add_css_class("markdown-editor");

        let editor_scroller = ScrolledWindow::new();
        editor_scroller.set_hexpand(true);
        editor_scroller.set_vexpand(true);
        editor_scroller.set_policy(PolicyType::Automatic, PolicyType::Automatic);
        editor_scroller.set_child(Some(&text_view));

        root.append(&header);
        root.append(&editor_scroller);

        Self {
            root,
            file_name,
            pick_button,
            dirty_label,
            quick_box,
            text_view,
            buffer,
            path: RefCell::new(None),
            style: Cell::new(DocumentStyle::default()),
            dirty: Cell::new(false),
            loading: Cell::new(false),
        }
    }

    fn text(&self) -> String {
        self.buffer
            .text(&self.buffer.start_iter(), &self.buffer.end_iter(), true)
            .to_string()
    }

    fn current_path(&self) -> Option<PathBuf> {
        self.path.borrow().clone()
    }

    fn set_dirty(&self, dirty: bool) {
        self.dirty.set(dirty);
        self.dirty_label
            .set_text(if dirty { "● 未保存" } else { "已保存" });
    }

    fn clear(&self) {
        self.loading.set(true);
        self.buffer.set_text("");
        self.loading.set(false);
        *self.path.borrow_mut() = None;
        self.style.set(DocumentStyle::default());
        self.file_name.set_text("未选择文件");
        self.file_name.set_tooltip_text(None);
        self.dirty_label.set_text("未打开");
        self.dirty.set(false);
    }

    fn show_path(&self, path: &Path) {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        self.file_name.set_text(&name);
        self.file_name
            .set_tooltip_text(Some(&path.display().to_string()));
    }
}

#[derive(Debug, Clone)]
struct Recovery {
    source: PathBuf,
    previous_name: PathBuf,
}

struct AppState {
    window: ApplicationWindow,
    left: Rc<Pane>,
    right: Rc<Pane>,
    status: Label,
    merge_button: Button,
    active: Cell<Side>,
    recovery: RefCell<Option<Recovery>>,
}

impl AppState {
    fn pane(&self, side: Side) -> &Rc<Pane> {
        match side {
            Side::Left => &self.left,
            Side::Right => &self.right,
        }
    }

    fn other_path(&self, side: Side) -> Option<PathBuf> {
        self.pane(match side {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        })
        .current_path()
    }

    fn set_status(&self, message: impl AsRef<str>) {
        self.status.set_text(message.as_ref());
    }

    fn refresh_quicks(self: &Rc<Self>) {
        refresh_quick_for(self, Side::Left);
        refresh_quick_for(self, Side::Right);
        self.refresh_merge_button();
    }

    fn refresh_merge_button(&self) {
        if self.recovery.borrow().is_some() {
            self.merge_button.set_label("重试回收");
            self.merge_button.set_sensitive(true);
            self.merge_button
                .set_tooltip_text(Some("目标已保存，重试将左侧文件移动到 .trash"));
            return;
        }

        let ready = self.left.current_path().is_some() && self.right.current_path().is_some();
        self.merge_button.set_label("插入并回收");
        self.merge_button.set_sensitive(ready);
        self.merge_button.set_tooltip_text(Some(
            "保存两侧，将左侧内容插入右侧光标处，再把左侧移入 .trash",
        ));
    }

    fn ask_leave_pane(self: &Rc<Self>, side: Side, action: impl Fn() + 'static) {
        let pane = self.pane(side).clone();
        if !pane.dirty.get() {
            action();
            return;
        }

        let app = self.clone();
        ask_unsaved(
            &self.window,
            "当前编辑区有未保存的修改。保存、放弃，还是取消切换？",
            move |choice| match choice {
                UnsavedChoice::Save => {
                    if app.save_pane(side) {
                        action();
                    }
                }
                UnsavedChoice::Discard => action(),
                UnsavedChoice::Cancel => app.set_status("已取消切换文件"),
            },
        );
    }

    fn choose_file(self: &Rc<Self>, side: Side) {
        if self.recovery.borrow().is_some() {
            show_error(
                &self.window,
                "请先完成回收",
                "右侧内容已经保存，但左侧文件尚未移入 .trash。请先点击“重试回收”。",
            );
            return;
        }

        self.ask_leave_pane(side, {
            let app = self.clone();
            move || open_file_dialog(&app, side)
        });
    }

    fn request_load(self: &Rc<Self>, side: Side, path: PathBuf) {
        if self.recovery.borrow().is_some() {
            show_error(
                &self.window,
                "请先完成回收",
                "右侧内容已经保存，但左侧文件尚未移入 .trash。请先点击“重试回收”。",
            );
            return;
        }
        if self.pane(side).current_path().as_deref() == Some(path.as_path()) {
            return;
        }

        self.ask_leave_pane(side, {
            let app = self.clone();
            move || {
                app.load_path(side, &path);
            }
        });
    }

    fn load_path(self: &Rc<Self>, side: Side, path: &Path) -> bool {
        let canonical = match canonical_markdown_path(path) {
            Ok(path) => path,
            Err(error) => {
                show_error(&self.window, "无法打开文件", &error.to_string());
                self.set_status(error.to_string());
                return false;
            }
        };

        if self
            .other_path(side)
            .is_some_and(|other| other.as_path() == canonical.as_path())
        {
            let message = format!("左右两侧不能打开同一个文件：{}", canonical.display());
            show_error(&self.window, "文件冲突", &message);
            self.set_status(message);
            return false;
        }

        match open_markdown(&canonical) {
            Ok(opened) => {
                let pane = self.pane(side);
                pane.loading.set(true);
                pane.buffer.set_text(&opened.document.text);
                pane.buffer.place_cursor(&pane.buffer.start_iter());
                pane.loading.set(false);
                pane.style.set(opened.document.style);
                *pane.path.borrow_mut() = Some(opened.path.clone());
                pane.show_path(&opened.path);
                pane.set_dirty(false);
                self.active.set(side);
                self.set_status(format!("已打开 {}", opened.path.display()));
                self.refresh_quicks();
                true
            }
            Err(error) => {
                show_error(&self.window, "无法打开文件", &error.to_string());
                self.set_status(error.to_string());
                false
            }
        }
    }

    fn save_pane(&self, side: Side) -> bool {
        let pane = self.pane(side);
        let Some(path) = pane.current_path() else {
            self.set_status("请先选择要保存的文件");
            return false;
        };
        let text = pane.text();
        match save_markdown(&path, &text, pane.style.get()) {
            Ok(()) => {
                pane.set_dirty(false);
                self.set_status(format!("已保存 {}", path.display()));
                true
            }
            Err(error) => {
                show_error(&self.window, "保存失败", &error.to_string());
                self.set_status(error.to_string());
                false
            }
        }
    }

    fn save_active(&self) {
        self.save_pane(self.active.get());
    }

    fn save_all_dirty(&self) -> bool {
        let left_ok = !self.left.dirty.get() || self.save_pane(Side::Left);
        if !left_ok {
            return false;
        }
        !self.right.dirty.get() || self.save_pane(Side::Right)
    }

    fn insert_left_into_right(&self) {
        let source = self.left.text();
        let buffer = &self.right.buffer;

        buffer.begin_user_action();
        let insert_offset = if let Some((mut start, mut end)) = buffer.selection_bounds() {
            let offset = start.offset();
            buffer.delete(&mut start, &mut end);
            offset
        } else {
            buffer.iter_at_mark(&buffer.get_insert()).offset()
        };

        let mut insert_at = buffer.iter_at_offset(insert_offset);
        buffer.insert(&mut insert_at, &source);
        buffer.place_cursor(&insert_at);
        buffer.end_user_action();
        self.right
            .text_view
            .scroll_to_mark(&buffer.get_insert(), 0.15, true, 0.0, 1.0);
    }

    fn perform_merge(self: &Rc<Self>) {
        if self.recovery.borrow().is_some() {
            self.retry_recovery();
            return;
        }

        let (Some(source), Some(target)) = (self.left.current_path(), self.right.current_path())
        else {
            self.set_status("请先选择左右两侧文件");
            return;
        };

        self.insert_left_into_right();
        let source_text = self.left.text();
        let target_text = self.right.text();
        let result = commit_merge(
            &source,
            &target,
            &source_text,
            &target_text,
            self.left.style.get(),
            self.right.style.get(),
        );

        match result {
            Ok(outcome) => {
                self.left.set_dirty(false);
                self.right.set_dirty(false);
                self.set_status(format!(
                    "已合并到 {}；源文件已移至 {}",
                    target.display(),
                    outcome.trashed_path.display()
                ));
                self.load_next_after_trash(&source);
            }
            Err(MergeError::SourceSave(error)) => {
                self.right.buffer.undo();
                show_error(&self.window, "合并已中止", &error.to_string());
                self.set_status(error.to_string());
            }
            Err(MergeError::TargetSave(error)) => {
                self.left.set_dirty(false);
                self.right.buffer.undo();
                show_error(
                    &self.window,
                    "合并已中止",
                    &format!("{error}\n源文件没有移动，右侧插入已撤销。"),
                );
                self.set_status(error.to_string());
            }
            Err(MergeError::Trash(error)) => {
                self.left.set_dirty(false);
                self.right.set_dirty(false);
                *self.recovery.borrow_mut() = Some(Recovery {
                    source: source.clone(),
                    previous_name: source
                        .file_name()
                        .map(PathBuf::from)
                        .unwrap_or_else(|| PathBuf::from("file.md")),
                });
                self.refresh_merge_button();
                show_error(
                    &self.window,
                    "源文件回收失败",
                    &format!(
                        "{error}\n右侧内容已经保存，源文件仍在原位置。请修复问题后点击“重试回收”；不要重新插入，否则会产生重复内容。"
                    ),
                );
                self.set_status(error.to_string());
            }
        }
    }

    fn retry_recovery(self: &Rc<Self>) {
        let recovery = self.recovery.borrow().clone();
        let Some(recovery) = recovery else {
            return;
        };

        if self.left.current_path().as_deref() == Some(recovery.source.as_path())
            && !self.save_pane(Side::Left)
        {
            return;
        }

        match move_to_trash(&recovery.source) {
            Ok(trashed) => {
                *self.recovery.borrow_mut() = None;
                self.left.set_dirty(false);
                self.set_status(format!("源文件已移至 {}", trashed.display()));
                self.load_next_after_trash_name(&recovery.previous_name);
            }
            Err(error) => {
                show_error(&self.window, "回收仍然失败", &error.to_string());
                self.set_status(error.to_string());
            }
        }
    }

    fn load_next_after_trash(self: &Rc<Self>, previous_path: &Path) {
        let previous_name = previous_path
            .file_name()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("file.md"));
        self.load_next_after_trash_name(&previous_name);
    }

    fn load_next_after_trash_name(self: &Rc<Self>, previous_name: &Path) {
        let Some(directory) = self
            .left
            .current_path()
            .or_else(|| {
                self.recovery
                    .borrow()
                    .as_ref()
                    .map(|item| item.source.clone())
            })
            .and_then(|path| path.parent().map(Path::to_path_buf))
        else {
            self.left.clear();
            self.refresh_quicks();
            return;
        };
        let excluded = self.other_path(Side::Left);
        let excluded_refs: Vec<&Path> = excluded.iter().map(PathBuf::as_path).collect();

        match next_markdown_after(&directory, previous_name, &excluded_refs) {
            Ok(Some(next)) => {
                self.load_path(Side::Left, &next);
            }
            Ok(None) => {
                self.left.clear();
                self.set_status("源文件已回收；该目录没有其他 Markdown 文件");
                self.refresh_quicks();
            }
            Err(error) => {
                self.left.clear();
                show_error(&self.window, "读取下一个文件失败", &error.to_string());
                self.set_status(error.to_string());
                self.refresh_quicks();
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum UnsavedChoice {
    Save,
    Discard,
    Cancel,
}

fn main() -> glib::ExitCode {
    let application = Application::builder()
        .application_id(APPLICATION_ID)
        .build();

    application.connect_startup(|app| {
        install_css();
        app.set_accels_for_action("win.save", &["<Primary>s"]);
    });

    application.connect_activate(build_ui);
    application.run()
}

fn build_ui(application: &Application) {
    let window = ApplicationWindow::builder()
        .application(application)
        .title("Notes Organizer")
        .default_width(1240)
        .default_height(820)
        .build();

    let left = Rc::new(Pane::new(Side::Left));
    let right = Rc::new(Pane::new(Side::Right));

    let merge_button = Button::with_label("插入并回收");
    merge_button.add_css_class("suggested-action");
    merge_button.add_css_class("merge-button");
    merge_button.set_sensitive(false);
    merge_button.set_valign(gtk::Align::Center);
    merge_button.set_halign(gtk::Align::Center);

    let merge_hint = Label::new(Some("保存后\n移动源文件"));
    merge_hint.add_css_class("dim-label");
    merge_hint.set_justify(gtk::Justification::Center);

    let middle = GtkBox::new(Orientation::Vertical, 10);
    middle.set_width_request(150);
    middle.set_vexpand(true);
    middle.set_halign(gtk::Align::Center);
    middle.set_valign(gtk::Align::Fill);
    let spacer_top = GtkBox::new(Orientation::Vertical, 0);
    spacer_top.set_vexpand(true);
    let spacer_bottom = GtkBox::new(Orientation::Vertical, 0);
    spacer_bottom.set_vexpand(true);
    middle.append(&spacer_top);
    middle.append(&merge_button);
    middle.append(&merge_hint);
    middle.append(&spacer_bottom);

    let columns = GtkBox::new(Orientation::Horizontal, 170);
    columns.set_homogeneous(true);
    columns.set_hexpand(true);
    columns.set_vexpand(true);
    columns.append(&left.root);
    columns.append(&right.root);

    let workspace = Overlay::new();
    workspace.set_margin_top(12);
    workspace.set_margin_bottom(12);
    workspace.set_margin_start(12);
    workspace.set_margin_end(12);
    workspace.set_hexpand(true);
    workspace.set_vexpand(true);
    workspace.set_child(Some(&columns));
    workspace.add_overlay(&middle);

    let status = Label::new(Some("选择左侧小文件和右侧大文件；Ctrl+S 保存当前编辑区"));
    status.set_xalign(0.0);
    status.set_ellipsize(gtk::pango::EllipsizeMode::End);
    status.set_margin_start(14);
    status.set_margin_end(14);
    status.set_margin_top(8);
    status.set_margin_bottom(8);
    status.add_css_class("status-bar");

    let root = GtkBox::new(Orientation::Vertical, 0);
    root.append(&workspace);
    root.append(&Separator::new(Orientation::Horizontal));
    root.append(&status);
    window.set_child(Some(&root));

    let app = Rc::new(AppState {
        window: window.clone(),
        left: left.clone(),
        right: right.clone(),
        status,
        merge_button: merge_button.clone(),
        active: Cell::new(Side::Left),
        recovery: RefCell::new(None),
    });

    wire_buffer_dirty(&left);
    wire_buffer_dirty(&right);
    wire_focus_tracking(&app, &left, Side::Left);
    wire_focus_tracking(&app, &right, Side::Right);
    wire_file_buttons(&app);
    wire_merge_button(&app);
    wire_save_action(&app);
    wire_close_request(&app);

    app.refresh_quicks();
    window.present();
}

fn wire_buffer_dirty(pane: &Rc<Pane>) {
    let dirty = pane.dirty.clone();
    let loading = pane.loading.clone();
    let dirty_label = pane.dirty_label.clone();
    pane.buffer.connect_changed(move |_| {
        if loading.get() {
            return;
        }
        dirty.set(true);
        dirty_label.set_text("● 未保存");
    });
}

fn wire_focus_tracking(app: &Rc<AppState>, pane: &Rc<Pane>, side: Side) {
    let focus = EventControllerFocus::new();
    let active = app.active.clone();
    focus.connect_enter(move |_| active.set(side));
    pane.text_view.add_controller(focus);
}

fn wire_file_buttons(app: &Rc<AppState>) {
    for (side, pane) in [(Side::Left, &app.left), (Side::Right, &app.right)] {
        let app_clone = app.clone();
        pane.pick_button.connect_clicked(move |_| {
            app_clone.choose_file(side);
        });
    }
}

fn wire_merge_button(app: &Rc<AppState>) {
    let app_clone = app.clone();
    app.merge_button.connect_clicked(move |_| {
        app_clone.perform_merge();
    });
}

fn wire_save_action(app: &Rc<AppState>) {
    let action = gio::SimpleAction::new("save", None);
    let app_clone = app.clone();
    action.connect_activate(move |_, _| app_clone.save_active());
    app.window.add_action(&action);
}

fn wire_close_request(app: &Rc<AppState>) {
    let app_clone = app.clone();
    app.window.connect_close_request(move |window| {
        let dirty = app_clone.left.dirty.get() || app_clone.right.dirty.get();
        if !dirty {
            return glib::Propagation::Proceed;
        }

        let app_for_dialog = app_clone.clone();
        let window_for_dialog = window.clone();
        ask_unsaved(
            window,
            "有未保存的修改。关闭前要保存吗？",
            move |choice| match choice {
                UnsavedChoice::Save => {
                    if app_for_dialog.save_all_dirty() {
                        window_for_dialog.close();
                    }
                }
                UnsavedChoice::Discard => window_for_dialog.close(),
                UnsavedChoice::Cancel => {
                    app_for_dialog.set_status("已取消关闭窗口");
                }
            },
        );
        glib::Propagation::Stop
    });
}

fn refresh_quick_for(app: &Rc<AppState>, side: Side) {
    let pane = app.pane(side);
    while let Some(child) = pane.quick_box.first_child() {
        pane.quick_box.remove(&child);
    }

    let Some(current) = pane.current_path() else {
        pane.quick_box
            .append(&quick_message("选择文件后可快捷切换同目录 Markdown"));
        return;
    };
    let Some(directory) = current.parent() else {
        pane.quick_box.append(&quick_message("无法读取所在目录"));
        return;
    };
    let other = app.other_path(side);
    let excluded: Vec<&Path> = other.iter().map(PathBuf::as_path).collect();

    match list_markdown_files(directory, &excluded) {
        Ok(files) => {
            let mut added = 0_usize;
            for path in files {
                if path == current {
                    continue;
                }
                let label = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                let button = Button::with_label(&label);
                button.add_css_class("flat");
                button.set_tooltip_text(Some(&path.display().to_string()));
                let app_clone = app.clone();
                let path_for_click = path.clone();
                button.connect_clicked(move |_| {
                    app_clone.request_load(side, path_for_click.clone());
                });
                pane.quick_box.append(&button);
                added += 1;
            }
            if added == 0 {
                pane.quick_box
                    .append(&quick_message("同目录没有其他 Markdown"));
            }
        }
        Err(error) => {
            let message = quick_message("快捷文件加载失败");
            message.set_tooltip_text(Some(&error.to_string()));
            pane.quick_box.append(&message);
        }
    }
}

fn quick_message(text: &str) -> Label {
    let label = Label::new(Some(text));
    label.add_css_class("dim-label");
    label.set_xalign(0.0);
    label
}

fn open_file_dialog(app: &Rc<AppState>, side: Side) {
    let dialog = FileDialog::builder()
        .title("选择 Markdown 文件")
        .modal(true)
        .accept_label("打开")
        .build();

    let markdown_filter = FileFilter::new();
    markdown_filter.set_name(Some("Markdown (*.md)"));
    markdown_filter.add_suffix("md");
    let filters = gio::ListStore::new::<FileFilter>();
    filters.append(&markdown_filter);
    dialog.set_filters(Some(&filters));
    dialog.set_default_filter(Some(&markdown_filter));

    if let Some(current) = app.pane(side).current_path()
        && let Some(directory) = current.parent()
    {
        dialog.set_initial_folder(Some(&gio::File::for_path(directory)));
    }

    let app_clone = app.clone();
    dialog.open(
        Some(&app.window),
        None::<&gio::Cancellable>,
        move |result| match result {
            Ok(file) => match file.path() {
                Some(path) => {
                    app_clone.request_load(side, path);
                }
                None => show_error(
                    &app_clone.window,
                    "无法打开文件",
                    "请选择本地文件，而不是远程位置。",
                ),
            },
            Err(error)
                if error.matches(gtk::DialogError::Cancelled)
                    || error.matches(gtk::DialogError::Dismissed) => {}
            Err(error) => show_error(&app_clone.window, "无法打开文件", &error.to_string()),
        },
    );
}

fn ask_unsaved(
    window: &ApplicationWindow,
    detail: &str,
    callback: impl FnOnce(UnsavedChoice) + 'static,
) {
    let dialog = AlertDialog::builder()
        .modal(true)
        .message("未保存的修改")
        .detail(detail)
        .buttons(["保存", "放弃", "取消"])
        .cancel_button(2)
        .default_button(0)
        .build();
    dialog.choose(Some(window), None::<&gio::Cancellable>, move |result| {
        let choice = match result {
            Ok(0) => UnsavedChoice::Save,
            Ok(1) => UnsavedChoice::Discard,
            _ => UnsavedChoice::Cancel,
        };
        callback(choice);
    });
}

fn show_error(window: &ApplicationWindow, title: &str, detail: &str) {
    let dialog = AlertDialog::builder()
        .modal(true)
        .message(title)
        .detail(detail)
        .buttons(["确定"])
        .cancel_button(0)
        .default_button(0)
        .build();
    dialog.choose(Some(window), None::<&gio::Cancellable>, |_| {});
}

fn install_css() {
    let provider = CssProvider::new();
    provider.load_from_string(
        r#"
        .markdown-editor {
            font-family: monospace;
            font-size: 14px;
        }
        .pane-title {
            font-weight: 700;
        }
        .merge-button {
            min-width: 118px;
            min-height: 42px;
        }
        .status-bar {
            font-size: 12px;
        }
        "#,
    );
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}
