use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use typsmthng_gtk::backend::rendered_preview::PreparedPreview;

use super::page_paintable::load_prepared;

use super::model::{
    format_elapsed, presentation_command_for_key, AnnotationStroke, Blackout, NormalizedPoint,
    PresentationCommand, PresentationState, PresentationTool, SlideNumberBuffer,
};

type RefreshCallback = Rc<dyn Fn()>;
type RefreshList = Rc<RefCell<Vec<RefreshCallback>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PresentationRole {
    Single,
    Audience,
    Presenter,
}

#[derive(Clone)]
pub struct PresentationController {
    application: gtk::Application,
    owner: gtk::ApplicationWindow,
    deck: Rc<RefCell<PreparedPreview>>,
    inline_notes: Rc<RefCell<Vec<String>>>,
    sidecar_notes: Rc<RefCell<Vec<String>>>,
    ink_layers: Rc<RefCell<Vec<glib::WeakRef<gtk::DrawingArea>>>>,
    laser_layers: Rc<RefCell<Vec<glib::WeakRef<gtk::DrawingArea>>>>,
    state: Rc<RefCell<PresentationState>>,
    windows: Rc<RefCell<Vec<gtk::ApplicationWindow>>>,
    audience_window: Rc<RefCell<Option<gtk::ApplicationWindow>>>,
    presenter_window: Rc<RefCell<Option<gtk::ApplicationWindow>>>,
    audience_monitor: Rc<Cell<Option<usize>>>,
    refreshers: RefreshList,
    number_buffer: Rc<RefCell<SlideNumberBuffer>>,
    timers: Rc<RefCell<Vec<glib::SourceId>>>,
    number_timeout: Rc<RefCell<Option<glib::SourceId>>>,
    scroll_accumulator: Rc<Cell<f64>>,
    last_scroll_navigation: Rc<Cell<Option<std::time::Instant>>>,
    annotation_color: Rc<Cell<(f64, f64, f64)>>,
    note_font_size: Rc<Cell<u32>>,
    pending_note_save: Rc<RefCell<Option<glib::SourceId>>>,
    pending_note_writes: Rc<RefCell<Vec<(usize, String)>>>,
    hud_timeout: Rc<RefCell<Option<glib::SourceId>>>,
    audience_cursor_timeout: Rc<RefCell<Option<glib::SourceId>>>,
    save_note_font_size: Rc<dyn Fn(u32)>,
    save_note: Rc<dyn Fn(usize, String) -> bool>,
}

impl PresentationController {
    pub fn new(
        application: &gtk::Application,
        owner: &gtk::ApplicationWindow,
        note_font_size: u32,
        save_note: Rc<dyn Fn(usize, String) -> bool>,
        save_note_font_size: Rc<dyn Fn(u32)>,
    ) -> Self {
        Self {
            application: application.clone(),
            owner: owner.clone(),
            deck: Rc::default(),
            inline_notes: Rc::new(RefCell::new(Vec::new())),
            sidecar_notes: Rc::new(RefCell::new(Vec::new())),
            ink_layers: Rc::default(),
            laser_layers: Rc::default(),
            state: Rc::new(RefCell::new(PresentationState::new(0))),
            windows: Rc::new(RefCell::new(Vec::new())),
            audience_window: Rc::new(RefCell::new(None)),
            presenter_window: Rc::new(RefCell::new(None)),
            audience_monitor: Rc::new(Cell::new(None)),
            refreshers: Rc::new(RefCell::new(Vec::new())),
            number_buffer: Rc::new(RefCell::new(SlideNumberBuffer::default())),
            timers: Rc::new(RefCell::new(Vec::new())),
            number_timeout: Rc::new(RefCell::new(None)),
            scroll_accumulator: Rc::new(Cell::new(0.0)),
            last_scroll_navigation: Rc::new(Cell::new(None)),
            annotation_color: Rc::new(Cell::new((1.0, 0.302, 0.0))),
            note_font_size: Rc::new(Cell::new(note_font_size.clamp(12, 34))),
            pending_note_save: Rc::new(RefCell::new(None)),
            pending_note_writes: Rc::new(RefCell::new(Vec::new())),
            hud_timeout: Rc::new(RefCell::new(None)),
            audience_cursor_timeout: Rc::new(RefCell::new(None)),
            save_note_font_size,
            save_note,
        }
    }

    pub fn set_notes(&self, inline: Vec<String>, sidecar: Vec<String>) {
        self.inline_notes.replace(inline);
        self.sidecar_notes.replace(sidecar);
    }

    pub fn set_deck(&self, deck: PreparedPreview) {
        let slide_count = deck.pages.len();
        self.deck.replace(deck);
        if self.window_count() == 0 {
            return;
        }
        // A recompile must not overwrite live edits with the last saved sidecar.
        self.sidecar_notes
            .borrow_mut()
            .resize(slide_count, String::new());
        let mut state = self.state.borrow_mut();
        state.finish_stroke();
        state.slide_count = slide_count;
        state.slide = state.slide.min(slide_count.saturating_sub(1));
        state.strokes.resize_with(slide_count, Vec::new);
        drop(state);
        self.refresh();
    }

    pub fn has_inline_note(&self, expected: &str) -> bool {
        self.inline_notes
            .borrow()
            .iter()
            .any(|note| note.contains(expected))
    }

    pub fn set_inline_notes(&self, notes: Vec<String>) {
        self.inline_notes.replace(notes);
        self.refresh();
    }

    pub fn page_count(&self) -> usize {
        self.deck.borrow().pages.len()
    }

    pub fn window_count(&self) -> usize {
        self.windows.borrow().len()
    }

    pub fn start_single(&self) {
        self.reset_session();
        let available_monitors = monitors();
        self.audience_monitor
            .set(owner_monitor_index(&self.owner, &available_monitors));
        let window = self.build_single_window();
        window.fullscreen();
        window.present();
        self.windows.borrow_mut().push(window);
    }

    pub fn start_presenter(&self) {
        self.reset_session();
        self.state.borrow_mut().notes_visible = true;
        let available_monitors = monitors();
        let owner_monitor = owner_monitor_index(&self.owner, &available_monitors);
        let audience_monitor = default_audience_monitor(available_monitors.len(), owner_monitor);
        self.audience_monitor.set(audience_monitor);
        let audience = self.build_stage_window("Audience — typsmthng", PresentationRole::Audience);
        if let Some(monitor) = audience_monitor.and_then(|index| available_monitors.get(index)) {
            audience.fullscreen_on_monitor(monitor);
        } else {
            audience.fullscreen();
        }
        audience.present();
        self.audience_window.replace(Some(audience.clone()));

        let presenter = self.build_presenter_window();
        presenter.present();
        self.presenter_window.replace(Some(presenter.clone()));
        self.windows.borrow_mut().extend([audience, presenter]);
    }

    pub fn end(&self) -> bool {
        if !self.flush_pending_note() {
            return false;
        }
        for timer in self.timers.borrow_mut().drain(..) {
            timer.remove();
        }
        if let Some(timeout) = self.number_timeout.borrow_mut().take() {
            timeout.remove();
        }
        if let Some(timeout) = self.hud_timeout.borrow_mut().take() {
            timeout.remove();
        }
        if let Some(timeout) = self.audience_cursor_timeout.borrow_mut().take() {
            timeout.remove();
        }
        self.audience_window.replace(None);
        self.presenter_window.replace(None);
        self.refreshers.borrow_mut().clear();
        self.ink_layers.borrow_mut().clear();
        self.laser_layers.borrow_mut().clear();
        let windows = self.windows.borrow_mut().drain(..).collect::<Vec<_>>();
        for window in windows {
            window.close();
        }
        self.owner.present();
        true
    }

    fn reset_session(&self) {
        self.state
            .replace(PresentationState::new(self.page_count()));
        self.annotation_color.set((1.0, 0.302, 0.0));
        self.number_buffer.replace(SlideNumberBuffer::default());
        self.scroll_accumulator.set(0.0);
        self.last_scroll_navigation.set(None);
    }

    fn audience_closed(&self, window: &gtk::ApplicationWindow, stage_refresh: &RefreshCallback) {
        if self
            .audience_window
            .borrow()
            .as_ref()
            .is_some_and(|audience| audience == window)
        {
            self.audience_window.replace(None);
        }
        self.windows
            .borrow_mut()
            .retain(|candidate| candidate != window);
        self.refreshers
            .borrow_mut()
            .retain(|refresh| !Rc::ptr_eq(refresh, stage_refresh));
        if let Some(timeout) = self.audience_cursor_timeout.borrow_mut().take() {
            timeout.remove();
        }
        self.refresh();
    }

    fn next(&self) {
        self.state.borrow_mut().next();
        self.refresh();
    }

    fn previous(&self) {
        self.state.borrow_mut().previous();
        self.refresh();
    }

    fn refresh(&self) {
        for refresh in self.refreshers.borrow().iter() {
            refresh();
        }
    }

    fn build_stage_window(&self, title: &str, role: PresentationRole) -> gtk::ApplicationWindow {
        let window = gtk::ApplicationWindow::builder()
            .application(&self.application)
            .title(title)
            .default_width(1280)
            .default_height(720)
            .build();
        window.add_css_class("presentation-shell");
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let stage = self.build_slide_stage(role);
        let stage_refresh = stage.refresh.clone();
        root.append(&stage.root);
        window.set_child(Some(&root));
        self.attach_input(&window, role, None);
        window.connect_close_request({
            let controller = self.clone();
            let stage_refresh = stage_refresh.clone();
            move |window| {
                if role == PresentationRole::Audience {
                    controller.audience_closed(window, &stage_refresh);
                    glib::Propagation::Proceed
                } else if controller.end() {
                    glib::Propagation::Proceed
                } else {
                    glib::Propagation::Stop
                }
            }
        });
        if role == PresentationRole::Audience {
            self.install_audience_cursor_hide(&window);
        }
        window
    }

    fn build_slide_stage(&self, role: PresentationRole) -> SlideStage {
        let root = gtk::Overlay::new();
        root.set_hexpand(true);
        root.set_vexpand(true);
        root.add_css_class("stage");
        let picture = gtk::Picture::new();
        picture.set_content_fit(gtk::ContentFit::Contain);
        picture.set_can_shrink(true);
        picture.set_hexpand(true);
        picture.set_vexpand(true);
        root.set_child(Some(&picture));

        let drawing = gtk::DrawingArea::new();
        self.ink_layers.borrow_mut().push(drawing.downgrade());
        drawing.set_focusable(true);
        // Otherwise the first toolbar button consumes Space and Enter on launch.
        drawing.connect_map(|drawing| {
            drawing.grab_focus();
        });
        self.attach_navigation(&drawing);
        drawing.set_hexpand(true);
        drawing.set_vexpand(true);
        root.add_overlay(&drawing);
        let blackout = gtk::Box::new(gtk::Orientation::Vertical, 0);
        blackout.set_hexpand(true);
        blackout.set_vexpand(true);
        blackout.set_visible(false);
        // A click restores a blank projection even if the pen is active.
        let restore = gtk::GestureClick::new();
        restore.connect_released({
            let controller = self.clone();
            move |_, _, _, _| controller.next()
        });
        blackout.add_controller(restore);
        let laser = gtk::DrawingArea::new();
        self.laser_layers.borrow_mut().push(laser.downgrade());
        laser.set_hexpand(true);
        laser.set_vexpand(true);
        laser.set_can_target(false);
        root.add_overlay(&laser);
        root.add_overlay(&blackout);
        laser.set_draw_func({
            let state = self.state.clone();
            let picture = picture.clone();
            move |_, cr, width, height| {
                let state = state.borrow();
                if state.tool != PresentationTool::Laser {
                    return;
                }
                let Some(point) = state.laser else { return };
                let slide = fitted_slide_rect(&picture, width as f64, height as f64);
                cr.set_source_rgba(1.0, 0.08, 0.02, 0.92);
                cr.arc(
                    slide.x + point.x * slide.width,
                    slide.y + point.y * slide.height,
                    9.0,
                    0.0,
                    std::f64::consts::TAU,
                );
                let _ = cr.fill();
            }
        });
        let motion = gtk::EventControllerMotion::new();
        motion.connect_motion({
            let state = self.state.clone();
            let layers = self.laser_layers.clone();
            let picture = picture.clone();
            move |motion_controller, x, y| {
                if state.borrow().tool == PresentationTool::Laser {
                    let Some(widget) = motion_controller.widget() else {
                        return;
                    };
                    state.borrow_mut().laser = normalize_to_slide(
                        &picture,
                        widget.width() as f64,
                        widget.height() as f64,
                        x,
                        y,
                    );
                    redraw(&layers);
                }
            }
        });
        motion.connect_leave({
            let state = self.state.clone();
            let layers = self.laser_layers.clone();
            move |_| {
                if state.borrow_mut().laser.take().is_some() {
                    redraw(&layers);
                }
            }
        });
        drawing.add_controller(motion);

        drawing.set_draw_func({
            let state = self.state.clone();
            let picture = picture.clone();
            move |_, cr, width, height| {
                let state = state.borrow();
                let slide = fitted_slide_rect(&picture, width as f64, height as f64);
                let Some(strokes) = state.strokes.get(state.slide) else {
                    return;
                };
                for stroke in strokes.iter().chain(state.pending.iter()) {
                    if stroke.points.is_empty() {
                        continue;
                    }
                    let (r, g, b, a) = stroke.color;
                    cr.set_source_rgba(r, g, b, a);
                    cr.set_line_cap(gtk::cairo::LineCap::Round);
                    cr.set_line_join(gtk::cairo::LineJoin::Round);
                    let line_width = match stroke.tool {
                        PresentationTool::Highlighter => (slide.width * 0.018).max(10.0),
                        _ => (slide.width * 0.004).max(3.0),
                    };
                    cr.set_line_width(line_width);
                    let first = stroke.points[0];
                    if stroke.points.len() == 1 {
                        cr.arc(
                            slide.x + first.x * slide.width,
                            slide.y + first.y * slide.height,
                            line_width / 2.0,
                            0.0,
                            std::f64::consts::TAU,
                        );
                        let _ = cr.fill();
                        continue;
                    }
                    cr.move_to(
                        slide.x + first.x * slide.width,
                        slide.y + first.y * slide.height,
                    );
                    for point in &stroke.points[1..] {
                        cr.line_to(
                            slide.x + point.x * slide.width,
                            slide.y + point.y * slide.height,
                        );
                    }
                    let _ = cr.stroke();
                }
            }
        });

        let drag = gtk::GestureDrag::new();
        drag.set_button(1);
        drag.connect_drag_begin({
            let state = self.state.clone();
            let picture = picture.clone();
            let annotation_color = self.annotation_color.clone();
            let controller = self.clone();
            move |gesture, x, y| {
                let Some(drawing) = gesture.widget().and_downcast::<gtk::DrawingArea>() else {
                    return;
                };
                drawing.grab_focus();
                let tool = state.borrow().tool;
                if matches!(tool, PresentationTool::Pen | PresentationTool::Highlighter) {
                    let width = drawing.width() as f64;
                    let height = drawing.height() as f64;
                    let (red, green, blue) = annotation_color.get();
                    let color = (
                        red,
                        green,
                        blue,
                        if tool == PresentationTool::Highlighter {
                            0.36
                        } else {
                            0.96
                        },
                    );
                    if let Some(point) = normalize_to_slide(&picture, width, height, x, y) {
                        state.borrow_mut().pending = Some(AnnotationStroke {
                            tool,
                            color,
                            points: vec![point],
                        });
                        redraw(&controller.ink_layers);
                    }
                } else if tool == PresentationTool::Eraser
                    && erase_stroke_at(&state, &picture, &drawing, x, y)
                {
                    controller.refresh();
                }
            }
        });
        drag.connect_drag_update({
            let picture = picture.clone();
            let state = self.state.clone();
            let controller = self.clone();
            move |gesture, dx, dy| {
                let Some((start_x, start_y)) = gesture.start_point() else {
                    return;
                };
                let Some(drawing) = gesture.widget().and_downcast::<gtk::DrawingArea>() else {
                    return;
                };
                let width = drawing.width() as f64;
                let height = drawing.height() as f64;
                let mut current = state.borrow_mut();
                if let Some(stroke) = &mut current.pending {
                    if let Some(point) =
                        normalize_to_slide(&picture, width, height, start_x + dx, start_y + dy)
                    {
                        stroke.points.push(point);
                        redraw(&controller.ink_layers);
                    }
                } else if current.tool == PresentationTool::Eraser {
                    drop(current);
                    if erase_stroke_at(&state, &picture, &drawing, start_x + dx, start_y + dy) {
                        controller.refresh();
                    }
                }
            }
        });
        drag.connect_drag_end({
            let state = self.state.clone();
            let controller = self.clone();
            move |_, _, _| {
                if state.borrow_mut().finish_stroke() {
                    controller.refresh();
                }
            }
        });
        drawing.add_controller(drag);

        let refresh: Rc<dyn Fn()> = {
            let deck = self.deck.clone();
            let state = self.state.clone();
            let picture = picture.clone();
            let drawing = drawing.clone();
            let blackout = blackout.clone();
            let laser = laser.clone();
            Rc::new(move || {
                let state = state.borrow();
                if let Some(page) = deck.borrow().pages.get(state.slide) {
                    load_prepared(&picture, page);
                } else {
                    picture.set_paintable(gtk::gdk::Paintable::NONE);
                }
                match if role == PresentationRole::Presenter {
                    Blackout::None
                } else {
                    state.blackout
                } {
                    Blackout::None => blackout.set_visible(false),
                    Blackout::Black => {
                        blackout.set_visible(true);
                        blackout.remove_css_class("whiteout");
                        blackout.add_css_class("blackout");
                    }
                    Blackout::White => {
                        blackout.set_visible(true);
                        blackout.remove_css_class("blackout");
                        blackout.add_css_class("whiteout");
                    }
                }
                drawing.queue_draw();
                laser.queue_draw();
            })
        };
        refresh();
        self.refreshers.borrow_mut().push(refresh.clone());
        SlideStage { root, refresh }
    }

    fn build_single_window(&self) -> gtk::ApplicationWindow {
        let window = gtk::ApplicationWindow::builder()
            .application(&self.application)
            .title("Presentation — typsmthng")
            .default_width(1280)
            .default_height(720)
            .build();
        window.add_css_class("presentation-shell");
        let overlay = gtk::Overlay::new();
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        content.append(&self.build_slide_stage(PresentationRole::Single).root);
        let notes = self.build_notes_panel();
        // Keep the stage width stable even when the next slide is much wider.
        let sidebar = gtk::Overlay::new();
        sidebar.set_size_request(384, -1);
        sidebar.add_overlay(&notes);
        sidebar.set_visible(false);
        content.append(&sidebar);
        overlay.set_child(Some(&content));

        let hud = gtk::Revealer::new();
        hud.set_transition_type(gtk::RevealerTransitionType::Crossfade);
        hud.set_transition_duration(150);
        hud.set_halign(gtk::Align::Center);
        hud.set_valign(gtk::Align::End);
        hud.set_margin_bottom(18);
        hud.set_margin_start(8);
        hud.set_margin_end(8);
        let controls = gtk::Box::new(gtk::Orientation::Vertical, 0);
        controls.add_css_class("show-hud");
        let (session, tools) = self.build_toolbar(&window, PresentationRole::Single);
        controls.append(&session);
        controls.append(&tools);
        hud.set_child(Some(&controls));
        overlay.add_overlay(&hud);
        self.refreshers.borrow_mut().push(Rc::new({
            let state = self.state.clone();
            let hud = hud.clone();
            move || {
                let state = state.borrow();
                let blank = state.blackout != Blackout::None;
                sidebar.set_visible(state.notes_visible && !blank);
                hud.set_visible(!blank);
                if state.notes_visible {
                    hud.set_reveal_child(true);
                }
            }
        }));
        // Reserve room below the notes while the two control rows are pinned.
        notes.set_margin_bottom(controls.measure(gtk::Orientation::Vertical, -1).0 + 30);
        window.set_child(Some(&overlay));
        self.attach_input(&window, PresentationRole::Single, Some(&hud));
        window.connect_close_request({
            let controller = self.clone();
            move |_| {
                if controller.end() {
                    glib::Propagation::Proceed
                } else {
                    glib::Propagation::Stop
                }
            }
        });

        let motion = gtk::EventControllerMotion::new();
        let hud_hover = gtk::EventControllerMotion::new();
        motion.connect_motion({
            let controller = self.clone();
            let hud = hud.clone();
            let hover = hud_hover.clone();
            move |motion, _, y| {
                // GTK can emit motion during a slide change with a stationary pointer.
                // Only reveal the controls at the bottom edge of the projection.
                let near_bottom = motion
                    .widget()
                    .is_some_and(|w| y >= f64::from(w.height() - 100));
                if near_bottom && hud.is_visible() && !hover.contains_pointer() {
                    controller.poke_hud(&hud);
                }
            }
        });
        overlay.add_controller(motion);
        hud_hover.connect_enter({
            let controller = self.clone();
            move |motion, _, _| {
                if let Some(hud) = motion.widget().and_downcast::<gtk::Revealer>() {
                    controller.hold_hud(&hud);
                }
            }
        });
        hud_hover.connect_leave({
            let controller = self.clone();
            move |motion| {
                if let Some(hud) = motion.widget().and_downcast::<gtk::Revealer>() {
                    controller.poke_hud(&hud);
                }
            }
        });
        hud.add_controller(hud_hover);
        self.poke_hud(&hud);
        window
    }

    fn build_notes_panel(&self) -> gtk::Box {
        let aside = gtk::Box::new(gtk::Orientation::Vertical, 10);
        aside.add_css_class("notes");
        aside.set_margin_top(12);
        aside.set_margin_bottom(12);
        aside.set_margin_start(12);
        aside.set_margin_end(12);
        let next_label = gtk::Label::new(None);
        next_label.add_css_class("heading");
        next_label.set_halign(gtk::Align::Start);
        aside.append(&next_label);
        let next_picture = gtk::Picture::new();
        next_picture.set_content_fit(gtk::ContentFit::Contain);
        let next_frame = gtk::AspectFrame::new(0.5, 0.5, 16.0 / 9.0, false);
        next_frame.set_child(Some(&next_picture));
        next_frame.set_size_request(230, 125);
        next_frame.add_css_class("next-slide");
        aside.append(&next_frame);
        let notes_header = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let notes_label = gtk::Label::new(Some("Speaker notes"));
        notes_label.add_css_class("heading");
        notes_label.set_halign(gtk::Align::Start);
        notes_label.set_hexpand(true);
        let notes_smaller = tool_button("list-remove-symbolic", "Smaller speaker notes");
        notes_smaller.add_css_class("flat");
        notes_smaller.set_focus_on_click(false);
        let notes_size = gtk::Label::new(Some(&self.note_font_size.get().to_string()));
        notes_size.add_css_class("mono");
        let notes_larger = tool_button("list-add-symbolic", "Larger speaker notes");
        notes_larger.add_css_class("flat");
        notes_larger.set_focus_on_click(false);
        notes_header.append(&notes_label);
        notes_header.append(&notes_smaller);
        notes_header.append(&notes_size);
        notes_header.append(&notes_larger);
        aside.append(&notes_header);
        let text = gtk::Box::new(gtk::Orientation::Vertical, 10);
        let inline_note = gtk::Label::new(None);
        inline_note.set_wrap(true);
        inline_note.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        inline_note.set_halign(gtk::Align::Start);
        inline_note.add_css_class("muted");
        inline_note.add_css_class("speaker-notes-text");
        text.append(&inline_note);
        let rendered_note = gtk::Picture::new();
        rendered_note.set_content_fit(gtk::ContentFit::Contain);
        rendered_note.set_can_shrink(true);
        rendered_note.set_size_request(230, 160);
        rendered_note.set_visible(false);
        text.append(&rendered_note);
        let note_buffer = gtk::TextBuffer::new(None::<&gtk::TextTagTable>);
        let note_view = gtk::TextView::with_buffer(&note_buffer);
        note_view.add_css_class("speaker-notes-text");
        note_view.set_wrap_mode(gtk::WrapMode::WordChar);
        note_view.set_top_margin(10);
        note_view.set_bottom_margin(10);
        note_view.set_left_margin(10);
        note_view.set_right_margin(10);
        note_view.set_pixels_below_lines(3);
        note_view.set_vexpand(true);
        note_view.set_size_request(-1, 110);
        let note_overlay = gtk::Overlay::new();
        note_overlay.set_child(Some(&note_view));
        let placeholder = gtk::Label::new(Some("Add speaker notes…"));
        placeholder.add_css_class("speaker-notes-text");
        placeholder.set_can_target(false);
        placeholder.set_halign(gtk::Align::Start);
        placeholder.set_valign(gtk::Align::Start);
        placeholder.set_margin_start(10);
        placeholder.set_margin_top(10);
        placeholder.add_css_class("muted");
        note_overlay.add_overlay(&placeholder);
        text.append(&note_overlay);
        let note_scroll = gtk::ScrolledWindow::new();
        note_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        note_scroll.set_vexpand(true);
        note_scroll.set_child(Some(&text));
        aside.append(&note_scroll);

        let notes_css = gtk::CssProvider::new();
        let apply_note_size: Rc<dyn Fn()> = {
            let notes_css = notes_css.clone();
            let note_font_size = self.note_font_size.clone();
            Rc::new(move || {
                notes_css.load_from_string(&format!(
                    ".speaker-notes-text {{ font-size: {}px; }}",
                    note_font_size.get()
                ));
            })
        };
        gtk::style_context_add_provider_for_display(
            &aside.display(),
            &notes_css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
        );
        aside.connect_destroy(move |aside| {
            gtk::style_context_remove_provider_for_display(&aside.display(), &notes_css)
        });
        apply_note_size();
        notes_smaller.connect_clicked({
            let note_font_size = self.note_font_size.clone();
            let save = self.save_note_font_size.clone();
            let apply = apply_note_size.clone();
            let label = notes_size.clone();
            move |_| {
                let size = note_font_size.get().saturating_sub(2).max(12);
                note_font_size.set(size);
                label.set_text(&size.to_string());
                apply();
                save(size);
            }
        });
        notes_larger.connect_clicked({
            let note_font_size = self.note_font_size.clone();
            let save = self.save_note_font_size.clone();
            let apply = apply_note_size.clone();
            let label = notes_size.clone();
            move |_| {
                let size = (note_font_size.get() + 2).min(34);
                note_font_size.set(size);
                label.set_text(&size.to_string());
                apply();
                save(size);
            }
        });

        let suppress_note_change = Rc::new(Cell::new(false));
        note_buffer.connect_changed({
            let suppress_note_change = suppress_note_change.clone();
            let state = self.state.clone();
            let sidecar_notes = self.sidecar_notes.clone();
            let controller = self.clone();
            move |buffer| {
                placeholder.set_visible(buffer.char_count() == 0);
                if suppress_note_change.get() {
                    return;
                }
                let text = buffer
                    .text(&buffer.start_iter(), &buffer.end_iter(), true)
                    .to_string();
                let slide = state.borrow().slide;
                let mut notes = sidecar_notes.borrow_mut();
                if notes.len() <= slide {
                    notes.resize(slide + 1, String::new());
                }
                notes[slide] = text.clone();
                drop(notes);
                controller.schedule_note_save(slide, text);
            }
        });

        let refresh: Rc<dyn Fn()> = {
            let state = self.state.clone();
            let deck = self.deck.clone();
            let inline_notes = self.inline_notes.clone();
            let sidecar_notes = self.sidecar_notes.clone();
            let displayed = Cell::new(None);
            let suppress_note_change = suppress_note_change.clone();
            let aside = aside.clone();
            Rc::new(move || {
                let slide = state.borrow().slide;
                aside.set_visible(state.borrow().notes_visible);
                if !state.borrow().notes_visible {
                    return;
                }
                let deck = deck.borrow();
                if let Some(page) = deck.pages.get(slide + 1) {
                    next_label.set_text(&format!("Up next  ·  Slide {}", slide + 2));
                    load_prepared(&next_picture, page);
                    next_frame.set_visible(true);
                } else {
                    next_label.set_text("End of presentation");
                    next_frame.set_visible(false);
                    next_picture.set_paintable(gtk::gdk::Paintable::NONE);
                }
                if displayed.replace(Some(slide)) != Some(slide) {
                    suppress_note_change.set(true);
                    note_buffer.set_text(
                        sidecar_notes
                            .borrow()
                            .get(slide)
                            .map(String::as_str)
                            .unwrap_or_default(),
                    );
                    note_buffer.place_cursor(&note_buffer.start_iter());
                    note_scroll.vadjustment().set_value(0.0);
                    suppress_note_change.set(false);
                }
                inline_note.set_label(
                    inline_notes
                        .borrow()
                        .get(slide)
                        .map(String::as_str)
                        .unwrap_or_default(),
                );
                inline_note.set_visible(!inline_note.label().is_empty());
                if let Some(Some(page)) = deck.rendered_notes.get(slide) {
                    load_prepared(&rendered_note, page);
                    rendered_note.set_visible(true);
                } else {
                    rendered_note.set_paintable(gtk::gdk::Paintable::NONE);
                    rendered_note.set_visible(false);
                }
            })
        };
        refresh();
        self.refreshers.borrow_mut().push(refresh);
        aside
    }

    fn build_presenter_window(&self) -> gtk::ApplicationWindow {
        let window = gtk::ApplicationWindow::builder()
            .application(&self.application)
            .title("Presenter console — typsmthng")
            .default_width(1240)
            .default_height(780)
            .build();
        window.add_css_class("presentation-shell");
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let console = gtk::Paned::new(gtk::Orientation::Horizontal);
        console.set_position(820);
        console.set_vexpand(true);
        console.set_start_child(Some(
            &self.build_slide_stage(PresentationRole::Presenter).root,
        ));
        console.set_end_child(Some(&self.build_notes_panel()));
        console.set_shrink_end_child(false);
        let (session, tools) = self.build_toolbar(&window, PresentationRole::Presenter);
        root.append(&session);
        root.append(&console);
        root.append(&tools);
        window.set_child(Some(&root));
        self.attach_input(&window, PresentationRole::Presenter, None);
        window.connect_close_request({
            let controller = self.clone();
            move |_| {
                if controller.end() {
                    glib::Propagation::Proceed
                } else {
                    glib::Propagation::Stop
                }
            }
        });

        window
    }

    fn schedule_note_save(&self, slide: usize, text: String) {
        if let Some(source) = self.pending_note_save.borrow_mut().take() {
            source.remove();
        }
        let mut pending = self.pending_note_writes.borrow_mut();
        pending.retain(|(pending_slide, _)| *pending_slide != slide);
        pending.push((slide, text));
        drop(pending);
        let controller = self.clone();
        let source = glib::timeout_add_local_once(Duration::from_millis(600), move || {
            controller.pending_note_save.borrow_mut().take();
            controller.flush_pending_note();
        });
        self.pending_note_save.replace(Some(source));
    }

    fn flush_pending_note(&self) -> bool {
        if let Some(source) = self.pending_note_save.borrow_mut().take() {
            source.remove();
        }
        let pending = std::mem::take(&mut *self.pending_note_writes.borrow_mut());
        let mut failed = Vec::new();
        for (slide, text) in pending {
            if !(self.save_note)(slide, text.clone()) {
                failed.push((slide, text));
            }
        }
        let saved_all = failed.is_empty();
        self.pending_note_writes.borrow_mut().extend(failed);
        saved_all
    }

    fn hold_hud(&self, hud: &gtk::Revealer) {
        if let Some(source) = self.hud_timeout.borrow_mut().take() {
            source.remove();
        }
        hud.set_reveal_child(true);
    }

    fn poke_hud(&self, hud: &gtk::Revealer) {
        self.hold_hud(hud);
        let timeout_slot = self.hud_timeout.clone();
        let timeout_callback = timeout_slot.clone();
        let state = self.state.clone();
        let hud = hud.clone();
        let source = glib::timeout_add_local_once(Duration::from_millis(2600), move || {
            timeout_callback.borrow_mut().take();
            let state = state.borrow();
            if !state.notes_visible || state.blackout != Blackout::None {
                hud.set_reveal_child(false);
            }
        });
        timeout_slot.replace(Some(source));
    }

    fn install_audience_cursor_hide(&self, window: &gtk::ApplicationWindow) {
        let motion = gtk::EventControllerMotion::new();
        motion.connect_motion({
            let controller = self.clone();
            move |motion, _, _| {
                if let Some(window) = motion.widget().and_downcast::<gtk::ApplicationWindow>() {
                    controller.poke_audience_cursor(&window);
                }
            }
        });
        window.add_controller(motion);
        self.poke_audience_cursor(window);
    }

    fn poke_audience_cursor(&self, window: &gtk::ApplicationWindow) {
        window.set_cursor_from_name(None);
        if let Some(source) = self.audience_cursor_timeout.borrow_mut().take() {
            source.remove();
        }
        let timeout_slot = self.audience_cursor_timeout.clone();
        let timeout_callback = timeout_slot.clone();
        let window = window.clone();
        let source = glib::timeout_add_local_once(Duration::from_millis(1800), move || {
            timeout_callback.borrow_mut().take();
            window.set_cursor_from_name(Some("none"));
        });
        timeout_slot.replace(Some(source));
    }

    fn open_audience_on_monitor(&self, index: usize) {
        let available = monitors();
        let Some(monitor) = available.get(index) else {
            return;
        };
        if let Some(window) = self.audience_window.borrow().as_ref() {
            window.fullscreen_on_monitor(monitor);
            window.present();
            self.audience_monitor.set(Some(index));
            return;
        }
        let audience = self.build_stage_window("Audience — typsmthng", PresentationRole::Audience);
        audience.fullscreen_on_monitor(monitor);
        audience.present();
        self.audience_monitor.set(Some(index));
        self.audience_window.replace(Some(audience.clone()));
        self.windows.borrow_mut().push(audience);
        self.refresh();
    }

    fn close_audience(&self) {
        let Some(audience) = self.audience_window.borrow_mut().take() else {
            return;
        };
        self.windows
            .borrow_mut()
            .retain(|candidate| candidate != &audience);
        if let Some(timeout) = self.audience_cursor_timeout.borrow_mut().take() {
            timeout.remove();
        }
        audience.close();
        self.refresh();
    }

    fn build_toolbar(
        &self,
        parent: &gtk::ApplicationWindow,
        role: PresentationRole,
    ) -> (gtk::Box, gtk::Box) {
        let session_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        session_row.add_css_class("presentation-toolbar");
        let tools_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        tools_row.add_css_class("presentation-toolbar");
        tools_row.add_css_class("show-tools");
        let output = gtk::Label::new(None);
        output.add_css_class("audience-status");
        output.set_visible(role == PresentationRole::Presenter);
        let previous = tool_button("go-previous-symbolic", "Previous slide");
        let next = tool_button("go-next-symbolic", "Next slide");
        let slide = gtk::Label::new(None);
        slide.add_css_class("slide-position");
        slide.set_tooltip_text(Some("Type a slide number and press Enter to jump"));
        let timer = gtk::Label::new(Some("00:00"));
        timer.add_css_class("show-timer");
        let clock = gtk::Label::new(Some("00:00"));
        clock.add_css_class("dim-label");
        let timer_toggle = tool_button("media-playback-pause-symbolic", "Pause / resume timer (T)");
        let timer_reset = tool_button("view-refresh-symbolic", "Reset timer (R)");
        timer_reset.add_css_class("flat");
        let pointer = gtk::ToggleButton::with_label("Pointer");
        pointer.set_active(true);
        let laser = gtk::ToggleButton::with_label("Laser");
        laser.set_group(Some(&pointer));
        let pen = gtk::ToggleButton::with_label("Pen");
        pen.set_group(Some(&pointer));
        let highlighter = gtk::ToggleButton::with_label("Highlight");
        highlighter.set_group(Some(&pointer));
        let eraser = gtk::ToggleButton::with_label("Eraser");
        eraser.set_group(Some(&pointer));
        let colors = gtk::DropDown::from_strings(&[
            "Orange", "Yellow", "Green", "Blue", "Pink", "Black", "White",
        ]);
        colors.set_tooltip_text(Some("Annotation colour"));
        let undo = tool_button("edit-undo-symbolic", "Undo last stroke (Ctrl+Z)");
        let clear = tool_button("edit-clear-all-symbolic", "Clear slide annotations (C)");
        let black = gtk::ToggleButton::with_label("Black");
        let white = gtk::ToggleButton::with_label("White");
        let grid = tool_button("view-grid-symbolic", "Slide grid (G)");
        let notes = gtk::ToggleButton::with_label("Notes");
        notes.set_tooltip_text(Some("Toggle speaker notes and next slide (S)"));
        let audience_toggle = gtk::Button::with_label("Close audience");
        audience_toggle.set_visible(role == PresentationRole::Presenter);
        let display_labels = monitor_labels();
        let display_label_refs = display_labels
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let displays = gtk::DropDown::from_strings(&display_label_refs);
        displays.set_visible(display_labels.len() > 1);
        displays.set_selected(self.audience_monitor.get().unwrap_or(0) as u32);
        displays.set_tooltip_text(Some("Audience display"));
        let exit = gtk::Button::with_label("End show");
        exit.add_css_class("destructive-action");
        let clock_icon = gtk::Image::from_icon_name("preferences-system-time-symbolic");
        clock_icon.add_css_class("dim-label");
        clock_icon.set_margin_start(8);
        for widget in [
            output.upcast_ref::<gtk::Widget>(),
            timer.upcast_ref(),
            timer_toggle.upcast_ref(),
            timer_reset.upcast_ref(),
            clock_icon.upcast_ref(),
            clock.upcast_ref(),
        ] {
            session_row.append(widget);
        }
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        session_row.append(&spacer);
        for widget in [
            audience_toggle.upcast_ref::<gtk::Widget>(),
            displays.upcast_ref(),
            exit.upcast_ref(),
        ] {
            session_row.append(widget);
        }
        for (button, icon, hint) in [
            (
                &pointer,
                "input-mouse-symbolic",
                "Pointer: click to advance",
            ),
            (&laser, "find-location-symbolic", "Laser pointer (L)"),
            (&pen, "document-edit-symbolic", "Pen (D)"),
            (&highlighter, "edit-select-all-symbolic", "Highlighter (H)"),
            (&eraser, "edit-clear-symbolic", "Eraser (E)"),
            (&black, "weather-clear-night-symbolic", "Black screen (B)"),
            (&white, "weather-clear-symbolic", "White screen (W)"),
        ] {
            button.set_icon_name(icon);
            button.add_css_class("flat");
            button.set_tooltip_text(Some(hint));
        }
        slide.set_width_chars(8);
        timer.set_tooltip_text(Some("Elapsed time"));
        clock.set_tooltip_text(Some("Local time"));
        let left_gap = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let right_gap = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        left_gap.set_hexpand(true);
        right_gap.set_hexpand(true);
        let drawing_tools = gtk::Box::new(gtk::Orientation::Horizontal, 1);
        drawing_tools.add_css_class("drawing-tools");
        for tool in [&pointer, &laser, &pen, &highlighter, &eraser] {
            tool.set_focus_on_click(false);
            drawing_tools.append(tool);
        }
        for button in [&previous, &next, &undo, &clear, &grid] {
            button.add_css_class("flat");
        }
        for widget in [
            grid.upcast_ref::<gtk::Widget>(),
            previous.upcast_ref::<gtk::Widget>(),
            slide.upcast_ref(),
            next.upcast_ref(),
            left_gap.upcast_ref(),
            drawing_tools.upcast_ref(),
            colors.upcast_ref(),
            undo.upcast_ref(),
            clear.upcast_ref(),
            right_gap.upcast_ref(),
            black.upcast_ref(),
            white.upcast_ref(),
            notes.upcast_ref(),
        ] {
            tools_row.append(widget);
        }
        for row in [&session_row, &tools_row] {
            let mut child = row.first_child();
            while let Some(widget) = child {
                widget.set_focus_on_click(false);
                child = widget.next_sibling();
            }
        }
        for (button, command) in [
            (&previous, PresentationCommand::Previous),
            (&next, PresentationCommand::Next),
            (laser.upcast_ref(), PresentationCommand::ToggleLaser),
            (pen.upcast_ref(), PresentationCommand::TogglePen),
            (
                highlighter.upcast_ref(),
                PresentationCommand::ToggleHighlighter,
            ),
            (eraser.upcast_ref(), PresentationCommand::ToggleEraser),
            (&undo, PresentationCommand::UndoStroke),
            (&clear, PresentationCommand::ClearAnnotations),
            (black.upcast_ref(), PresentationCommand::ToggleBlack),
            (white.upcast_ref(), PresentationCommand::ToggleWhite),
            (&timer_toggle, PresentationCommand::ToggleTimer),
            (&timer_reset, PresentationCommand::ResetTimer),
            (&grid, PresentationCommand::ToggleGrid),
            (notes.upcast_ref(), PresentationCommand::ToggleNotes),
            (&exit, PresentationCommand::Exit),
        ] {
            let controller = self.clone();
            let parent = parent.downgrade();
            button.connect_clicked(move |_| {
                if let Some(parent) = parent.upgrade() {
                    controller.apply_command(command, &parent, role);
                }
            });
        }
        pointer.connect_clicked({
            let state = self.state.clone();
            let controller = self.clone();
            move |_| {
                state.borrow_mut().tool = PresentationTool::Pointer;
                controller.refresh();
            }
        });
        colors.connect_selected_notify({
            let annotation_color = self.annotation_color.clone();
            move |picker| {
                annotation_color.set(match picker.selected() {
                    1 => (1.0, 0.831, 0.0),
                    2 => (0.169, 0.831, 0.42),
                    3 => (0.231, 0.616, 1.0),
                    4 => (1.0, 0.231, 0.502),
                    5 => (0.067, 0.067, 0.067),
                    6 => (1.0, 1.0, 1.0),
                    _ => (1.0, 0.302, 0.0),
                });
            }
        });
        displays.connect_selected_notify({
            let controller = self.clone();
            let parent = parent.downgrade();
            move |chooser| {
                let selected = chooser.selected() as usize;
                let available = monitors();
                if let Some(monitor) = available.get(selected) {
                    if role == PresentationRole::Presenter {
                        if let Some(window) = controller.audience_window.borrow().as_ref() {
                            window.fullscreen_on_monitor(monitor);
                            controller.audience_monitor.set(Some(selected));
                        }
                    } else if let Some(parent) = parent.upgrade() {
                        parent.fullscreen_on_monitor(monitor);
                        controller.audience_monitor.set(Some(selected));
                    }
                }
            }
        });
        audience_toggle.connect_clicked({
            let controller = self.clone();
            let displays = displays.clone();
            move |_| {
                if controller.audience_window.borrow().is_some() {
                    controller.close_audience();
                } else {
                    controller.open_audience_on_monitor(displays.selected() as usize);
                }
            }
        });
        let state = self.state.clone();
        let update_time: RefreshCallback = Rc::new({
            let timer = timer.clone();
            move || {
                let state = state.borrow();
                timer.set_text(&format_elapsed(state.elapsed()));
                clock.set_text(&glib::DateTime::now_local().map_or_else(
                    |_| "--:--".to_string(),
                    |now| {
                        now.format("%H:%M")
                            .map_or_else(|_| "--:--".into(), |v| v.into())
                    },
                ));
            }
        });
        let tick = update_time.clone();
        let timer_source = glib::timeout_add_local(Duration::from_secs(1), move || {
            tick();
            glib::ControlFlow::Continue
        });
        self.timers.borrow_mut().push(timer_source);
        let refresh: Rc<dyn Fn()> = {
            let state = self.state.clone();
            let number = self.number_buffer.clone();
            let pointer = pointer.clone();
            let laser = laser.clone();
            let pen = pen.clone();
            let highlighter = highlighter.clone();
            let eraser = eraser.clone();
            let black = black.clone();
            let white = white.clone();
            let notes = notes.clone();
            let audience_toggle = audience_toggle.clone();
            let audience_window = self.audience_window.clone();
            Rc::new(move || {
                update_time();
                let state = state.borrow();
                let position = (state.slide + 1).min(state.slide_count);
                let number = number.borrow();
                if number.display().is_empty() {
                    slide.set_text(&format!("{position} / {}", state.slide_count));
                    slide.remove_css_class("accent");
                } else {
                    slide.set_text(&format!("Go to {}", number.display()));
                    slide.add_css_class("accent");
                }
                let blank = state.blackout != Blackout::None;
                previous.set_sensitive(blank || state.slide > 0);
                next.set_sensitive(blank || position < state.slide_count);
                let has_ink = state
                    .strokes
                    .get(state.slide)
                    .is_some_and(|strokes| !strokes.is_empty());
                undo.set_sensitive(has_ink);
                clear.set_sensitive(has_ink);
                if state.timer_running {
                    timer_toggle.set_icon_name("media-playback-pause-symbolic");
                    timer.remove_css_class("warning");
                } else {
                    timer_toggle.set_icon_name("media-playback-start-symbolic");
                    timer.add_css_class("warning");
                }
                let live = audience_window.borrow().is_some();
                output.set_text(match (live, state.blackout) {
                    (false, _) => "Audience off",
                    (true, Blackout::None) => "●  Live",
                    (true, Blackout::Black) => "Black screen",
                    (true, Blackout::White) => "White screen",
                });
                if live && !blank {
                    output.add_css_class("on-air");
                } else {
                    output.remove_css_class("on-air");
                }
                pointer.set_active(state.tool == PresentationTool::Pointer);
                laser.set_active(state.tool == PresentationTool::Laser);
                pen.set_active(state.tool == PresentationTool::Pen);
                highlighter.set_active(state.tool == PresentationTool::Highlighter);
                eraser.set_active(state.tool == PresentationTool::Eraser);
                black.set_active(state.blackout == Blackout::Black);
                white.set_active(state.blackout == Blackout::White);
                notes.set_active(state.notes_visible);
                audience_toggle.set_label(if audience_window.borrow().is_some() {
                    "Close audience"
                } else {
                    "Open audience"
                });
            })
        };
        refresh();
        self.refreshers.borrow_mut().push(refresh);
        (session_row, tools_row)
    }

    fn show_grid(&self, parent: &gtk::ApplicationWindow) {
        let window = gtk::Window::builder()
            .title("Slide grid")
            .transient_for(parent)
            .modal(true)
            .default_width(900)
            .destroy_with_parent(true)
            .build();
        super::dismiss_on_escape(&window);
        let flow = gtk::FlowBox::new();
        flow.set_selection_mode(gtk::SelectionMode::None);
        flow.set_homogeneous(true);
        flow.set_max_children_per_line(3);
        flow.set_valign(gtk::Align::Start);
        flow.set_column_spacing(12);
        flow.set_row_spacing(12);
        flow.set_margin_top(16);
        flow.set_margin_bottom(16);
        flow.set_margin_start(16);
        flow.set_margin_end(16);
        let (current_slide, annotated_slides) = {
            let state = self.state.borrow();
            (
                state.slide,
                state
                    .strokes
                    .iter()
                    .map(|strokes| !strokes.is_empty())
                    .collect::<Vec<_>>(),
            )
        };
        for (index, page) in self.deck.borrow().pages.iter().enumerate() {
            let button = gtk::Button::new();
            if index == current_slide {
                button.add_css_class("annotation-active");
                button.set_tooltip_text(Some("Current slide"));
            }
            let cell = gtk::Box::new(gtk::Orientation::Vertical, 5);
            let picture = gtk::Picture::new();
            load_prepared(&picture, page);
            picture.set_content_fit(gtk::ContentFit::Contain);
            // A full-size page's natural width would force one column per row.
            let thumbnail = gtk::Overlay::new();
            thumbnail.set_size_request(210, 134);
            thumbnail.add_overlay(&picture);
            cell.append(&thumbnail);
            let mut label = format!("Slide {}", index + 1);
            if index == current_slide {
                label.push_str(" · Current");
            }
            if annotated_slides.get(index).copied().unwrap_or(false) {
                label.push_str(" · Annotated");
            }
            cell.append(&gtk::Label::new(Some(&label)));
            button.set_child(Some(&cell));
            button.connect_clicked({
                let controller = self.clone();
                let window = window.downgrade();
                move |_| {
                    controller.state.borrow_mut().goto(index);
                    controller.refresh();
                    if let Some(window) = window.upgrade() {
                        window.close();
                    }
                }
            });
            if index == current_slide {
                button.connect_map(|button| {
                    button.grab_focus();
                });
            }
            flow.insert(&button, -1);
        }
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_propagate_natural_height(true);
        scroll.set_max_content_height(640);
        scroll.set_child(Some(&flow));
        window.set_child(Some(&scroll));
        window.present();
    }

    fn attach_input(
        &self,
        window: &gtk::ApplicationWindow,
        role: PresentationRole,
        hud: Option<&gtk::Revealer>,
    ) {
        let (undo, primary) = gtk::accelerator_parse("<Primary>z").expect("undo shortcut");
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed({
            let controller = self.clone();
            let window = window.downgrade();
            let hud = hud.cloned();
            move |_, key, _, modifiers| {
                let Some(window) = window.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                if gtk::prelude::GtkWindowExt::focus(&window)
                    .is_some_and(|widget| widget.is::<gtk::TextView>())
                {
                    if key == gtk::gdk::Key::Escape {
                        gtk::prelude::GtkWindowExt::set_focus(&window, gtk::Widget::NONE);
                        return glib::Propagation::Stop;
                    }
                    return glib::Propagation::Proceed;
                }
                if key.to_lower() == undo
                    && (modifiers & gtk::accelerator_get_default_mod_mask()) == primary
                {
                    controller.apply_command(PresentationCommand::UndoStroke, &window, role);
                    return glib::Propagation::Stop;
                }
                if modifiers.intersects(
                    gtk::gdk::ModifierType::CONTROL_MASK
                        | gtk::gdk::ModifierType::ALT_MASK
                        | gtk::gdk::ModifierType::META_MASK
                        | gtk::gdk::ModifierType::SUPER_MASK,
                ) {
                    return glib::Propagation::Proceed;
                }
                let name = key.name().map(|name| name.to_string()).unwrap_or_default();
                let command = presentation_command_for_key(&name);
                // Keep the projected slide clear when navigating from the keyboard.
                if let Some(hud) = &hud {
                    if !matches!(
                        command,
                        Some(
                            PresentationCommand::Next
                                | PresentationCommand::Previous
                                | PresentationCommand::First
                                | PresentationCommand::Last
                        )
                    ) {
                        controller.poke_hud(hud);
                    }
                }
                if modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK)
                    && (name == "space" || name == "Return")
                {
                    controller.previous();
                    return glib::Propagation::Stop;
                }
                if let Some(digit) = key.to_unicode().filter(char::is_ascii_digit) {
                    gtk::prelude::GtkWindowExt::set_focus(&window, gtk::Widget::NONE);
                    controller.number_buffer.borrow_mut().push_digit(digit);
                    if let Some(timeout) = controller.number_timeout.borrow_mut().take() {
                        timeout.remove();
                    }
                    controller.refresh();
                    let on_timeout = controller.clone();
                    let timeout =
                        glib::timeout_add_local_once(Duration::from_millis(1800), move || {
                            on_timeout.number_timeout.borrow_mut().take();
                            on_timeout.number_buffer.borrow_mut().clear();
                            on_timeout.refresh();
                        });
                    controller.number_timeout.replace(Some(timeout));
                    return glib::Propagation::Stop;
                }
                if !controller.number_buffer.borrow().display().is_empty() {
                    if let Some(timeout) = controller.number_timeout.borrow_mut().take() {
                        timeout.remove();
                    }
                    let count = controller.page_count();
                    let slide = controller.number_buffer.borrow_mut().commit(count);
                    if matches!(
                        name.as_str(),
                        "Return" | "KP_Enter" | "Escape" | "BackSpace"
                    ) {
                        if matches!(name.as_str(), "Return" | "KP_Enter") {
                            if let Some(slide) = slide {
                                controller.state.borrow_mut().goto(slide);
                            }
                        }
                        controller.refresh();
                        return glib::Propagation::Stop;
                    }
                    controller.refresh();
                }
                let Some(command) = command else {
                    return glib::Propagation::Proceed;
                };
                controller.apply_command(command, &window, role);
                glib::Propagation::Stop
            }
        });
        window.add_controller(keys);
    }

    fn attach_navigation(&self, stage: &gtk::DrawingArea) {
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        scroll.connect_scroll({
            let controller = self.clone();
            move |_, _, dy| {
                let now = std::time::Instant::now();
                if controller
                    .last_scroll_navigation
                    .get()
                    .is_some_and(|last| now.duration_since(last) < Duration::from_millis(350))
                {
                    return glib::Propagation::Stop;
                }
                let accumulated = controller.scroll_accumulator.get() + dy;
                controller.scroll_accumulator.set(accumulated);
                if accumulated.abs() >= 1.0 {
                    if accumulated > 0.0 {
                        controller.next();
                    } else {
                        controller.previous();
                    }
                    controller.scroll_accumulator.set(0.0);
                    controller.last_scroll_navigation.set(Some(now));
                }
                glib::Propagation::Stop
            }
        });
        stage.add_controller(scroll);

        let click = gtk::GestureClick::new();
        click.set_button(0);
        click.connect_released({
            let controller = self.clone();
            move |gesture, _, _, _| {
                if controller.state.borrow().tool != PresentationTool::Pointer {
                    return;
                }
                match gesture.current_button() {
                    1 | 5 => controller.next(),
                    3 | 4 => controller.previous(),
                    _ => {}
                }
            }
        });
        stage.add_controller(click);
    }

    fn apply_command(
        &self,
        command: PresentationCommand,
        window: &gtk::ApplicationWindow,
        role: PresentationRole,
    ) {
        let mut state = self.state.borrow_mut();
        match command {
            PresentationCommand::Next => state.next(),
            PresentationCommand::Previous => state.previous(),
            PresentationCommand::First => state.goto(0),
            PresentationCommand::Last => {
                let last = state.slide_count.saturating_sub(1);
                state.goto(last);
            }
            PresentationCommand::ToggleBlack => {
                state.blackout = if state.blackout == Blackout::Black {
                    Blackout::None
                } else {
                    Blackout::Black
                }
            }
            PresentationCommand::ToggleWhite => {
                state.blackout = if state.blackout == Blackout::White {
                    Blackout::None
                } else {
                    Blackout::White
                }
            }
            PresentationCommand::ToggleLaser => {
                state.tool = if state.tool == PresentationTool::Laser {
                    PresentationTool::Pointer
                } else {
                    PresentationTool::Laser
                }
            }
            PresentationCommand::TogglePen => {
                state.tool = if state.tool == PresentationTool::Pen {
                    PresentationTool::Pointer
                } else {
                    PresentationTool::Pen
                }
            }
            PresentationCommand::ToggleHighlighter => {
                state.tool = if state.tool == PresentationTool::Highlighter {
                    PresentationTool::Pointer
                } else {
                    PresentationTool::Highlighter
                }
            }
            PresentationCommand::ToggleEraser => {
                state.tool = if state.tool == PresentationTool::Eraser {
                    PresentationTool::Pointer
                } else {
                    PresentationTool::Eraser
                }
            }
            PresentationCommand::UndoStroke => state.undo_stroke(),
            PresentationCommand::ClearAnnotations => {
                state.pending = None;
                let slide = state.slide;
                if let Some(strokes) = state.strokes.get_mut(slide) {
                    strokes.clear();
                }
            }
            PresentationCommand::ToggleTimer => state.toggle_timer(),
            PresentationCommand::ResetTimer => state.reset_timer(),
            PresentationCommand::ToggleFullscreen => {
                drop(state);
                if role == PresentationRole::Audience {
                    return;
                }
                if window.is_fullscreen() {
                    window.unfullscreen();
                } else {
                    window.fullscreen();
                }
                self.refresh();
                return;
            }
            PresentationCommand::ToggleGrid => {
                drop(state);
                let target = if role == PresentationRole::Audience {
                    self.presenter_window
                        .borrow()
                        .as_ref()
                        .cloned()
                        .unwrap_or_else(|| window.clone())
                } else {
                    window.clone()
                };
                self.show_grid(&target);
                return;
            }
            PresentationCommand::ToggleNotes => {
                state.notes_visible = !state.notes_visible;
            }
            PresentationCommand::Exit => {
                drop(state);
                self.end();
                return;
            }
        }
        drop(state);
        self.refresh();
    }
}

fn redraw(layers: &RefCell<Vec<glib::WeakRef<gtk::DrawingArea>>>) {
    layers.borrow_mut().retain(|weak| {
        let Some(layer) = weak.upgrade() else {
            return false;
        };
        layer.queue_draw();
        true
    });
}

struct SlideStage {
    root: gtk::Overlay,
    refresh: RefreshCallback,
}

#[derive(Debug, Clone, Copy)]
struct SlideRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

fn fitted_slide_rect(picture: &gtk::Picture, width: f64, height: f64) -> SlideRect {
    let (intrinsic_width, intrinsic_height) = picture
        .paintable()
        .map(|paintable| {
            (
                paintable.intrinsic_width().max(1) as f64,
                paintable.intrinsic_height().max(1) as f64,
            )
        })
        .unwrap_or((width.max(1.0), height.max(1.0)));
    let content_aspect = intrinsic_width / intrinsic_height;
    let viewport_aspect = width.max(1.0) / height.max(1.0);
    if content_aspect >= viewport_aspect {
        let fitted_height = width / content_aspect;
        SlideRect {
            x: 0.0,
            y: (height - fitted_height) / 2.0,
            width,
            height: fitted_height,
        }
    } else {
        let fitted_width = height * content_aspect;
        SlideRect {
            x: (width - fitted_width) / 2.0,
            y: 0.0,
            width: fitted_width,
            height,
        }
    }
}

fn normalize_to_slide(
    picture: &gtk::Picture,
    width: f64,
    height: f64,
    x: f64,
    y: f64,
) -> Option<NormalizedPoint> {
    let slide = fitted_slide_rect(picture, width.max(1.0), height.max(1.0));
    if x < slide.x || x > slide.x + slide.width || y < slide.y || y > slide.y + slide.height {
        return None;
    }
    Some(NormalizedPoint::new(
        (x - slide.x) / slide.width.max(1.0),
        (y - slide.y) / slide.height.max(1.0),
    ))
}

fn erase_stroke_at(
    state: &Rc<RefCell<PresentationState>>,
    picture: &gtk::Picture,
    drawing: &gtk::DrawingArea,
    x: f64,
    y: f64,
) -> bool {
    let Some(point) = normalize_to_slide(
        picture,
        drawing.width() as f64,
        drawing.height() as f64,
        x,
        y,
    ) else {
        return false;
    };
    let slide = state.borrow().slide;
    let mut state = state.borrow_mut();
    let Some(strokes) = state.strokes.get_mut(slide) else {
        return false;
    };
    let Some((index, _)) = strokes
        .iter()
        .enumerate()
        .filter_map(|(index, stroke)| {
            stroke
                .points
                .iter()
                .map(|candidate| (candidate.x - point.x).hypot(candidate.y - point.y))
                .reduce(f64::min)
                .map(|distance| (index, distance))
        })
        .filter(|(_, distance)| *distance <= 0.05)
        .min_by(|(_, a), (_, b)| a.total_cmp(b))
    else {
        return false;
    };
    strokes.remove(index);
    true
}

fn owner_monitor_index(
    owner: &gtk::ApplicationWindow,
    available: &[gtk::gdk::Monitor],
) -> Option<usize> {
    let display = gtk::prelude::WidgetExt::display(owner);
    let surface = owner.surface()?;
    let monitor = display.monitor_at_surface(&surface)?;
    available.iter().position(|candidate| candidate == &monitor)
}

fn default_audience_monitor(count: usize, owner_monitor: Option<usize>) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let owner_monitor = owner_monitor.unwrap_or(0).min(count - 1);
    (0..count)
        .find(|index| *index != owner_monitor)
        .or(Some(owner_monitor))
}

fn tool_button(icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_tooltip_text(Some(tooltip));
    button
}

fn monitors() -> Vec<gtk::gdk::Monitor> {
    let Some(display) = gtk::gdk::Display::default() else {
        return Vec::new();
    };
    let model = display.monitors();
    (0..model.n_items())
        .filter_map(|index| model.item(index)?.downcast::<gtk::gdk::Monitor>().ok())
        .collect()
}

fn monitor_labels() -> Vec<String> {
    let count = monitors().len();
    if count <= 1 {
        vec!["Primary display".into()]
    } else {
        (1..=count)
            .map(|index| format!("Display {index}"))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::default_audience_monitor;

    #[test]
    fn audience_monitor_avoids_the_presenter_display() {
        assert_eq!(default_audience_monitor(0, None), None);
        assert_eq!(default_audience_monitor(1, Some(0)), Some(0));
        assert_eq!(default_audience_monitor(2, Some(0)), Some(1));
        assert_eq!(default_audience_monitor(2, Some(1)), Some(0));
        assert_eq!(default_audience_monitor(5, Some(3)), Some(0));
    }
}
