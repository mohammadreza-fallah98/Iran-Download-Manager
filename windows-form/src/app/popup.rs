//! Dialogs as real Windows windows: they can be dragged anywhere, also outside the main window.

use std::hash::Hash;

const MARGIN: f32 = 8.0;
const START_HEIGHT: f32 = 160.0;
const FOCUS_FRAMES: u8 = 3;

#[derive(Clone, Copy, Default)]
struct PopupState {
    frame: u64,
    focus_left: u8,
    size: egui::Vec2,
}

/// Shows one frame of a dialog window that grows to fit its content.
/// Returns true when the user pressed the close button of the window.
pub(super) fn dialog(ctx: &egui::Context, key: impl Hash, title: String, width: f32, mut add: impl FnMut(&mut egui::Ui)) -> bool {
    let id = egui::Id::new(("popup", key));
    let frame = ctx.cumulative_pass_nr();
    let monitor = ctx.input(|i| i.viewport().monitor_size);
    let mut state: PopupState = ctx.data(|d| d.get_temp(id)).unwrap_or_default();
    // Not shown in the last frames means it was just opened
    if state.size == egui::Vec2::ZERO || frame > state.frame + 2 {
        state = PopupState { frame, focus_left: FOCUS_FRAMES, size: egui::vec2(width, START_HEIGHT) };
    }
    state.frame = frame;

    let mut builder = egui::ViewportBuilder::default().with_title(title.clone()).with_inner_size(state.size).with_resizable(false).with_minimize_button(false).with_maximize_button(false);
    if let Some(mon) = monitor {
        // Only used when the window is created; afterwards the user's position is kept
        if state.focus_left == FOCUS_FRAMES {
            builder = builder.with_position(egui::pos2(((mon.x - width) / 2.0).max(0.0), (mon.y / 5.0).max(0.0)));
        }
    }

    let mut closed = false;
    ctx.show_viewport_immediate(egui::ViewportId::from_hash_of(id), builder, |ctx, class| {
        if class == egui::ViewportClass::Embedded {
            egui::Window::new(title.clone()).id(id).collapsible(false).resizable(false).show(ctx, |ui| add(ui));
            return;
        }
        if state.focus_left > 0 {
            state.focus_left -= 1;
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            crate::tray::raise_window(&title);
            ctx.request_repaint();
        }
        let frame_style = egui::Frame::central_panel(&ctx.style()).inner_margin(MARGIN);
        let content = egui::CentralPanel::default().frame(frame_style).show(ctx, |ui| egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| ui.vertical(|ui| add(ui)).response.rect.size()).inner).inner;
        let mut wanted = egui::vec2(state.size.x.max(content.x + MARGIN * 2.0), content.y + MARGIN * 2.0);
        if let Some(mon) = ctx.input(|i| i.viewport().monitor_size).or(monitor) {
            wanted = wanted.min(mon * 0.9);
        }
        if (wanted - state.size).abs().max_elem() > 1.0 {
            state.size = wanted;
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(wanted));
            ctx.request_repaint();
        }
        closed = ctx.input(|i| i.viewport().close_requested());
    });
    ctx.data_mut(|d| d.insert_temp(id, state));
    closed
}
