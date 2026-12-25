//! The queue window (schedule and files of every queue, plus the download limit) and its timer logic.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum QueueTab {
    #[default]
    Schedule,
    Files,
}

#[derive(Default)]
pub(super) struct QueueWindow {
    /// `None` shows the download limit page.
    pub(super) queue: Option<u32>,
    pub(super) tab: QueueTab,
    selected: HashSet<u64>,
}

const DAY_NAMES: [&str; 7] = ["Saturday", "Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday"];

impl App {
    pub(super) fn open_queue_window(&mut self, queue: u32) {
        self.queue_window = Some(QueueWindow { queue: Some(queue), ..Default::default() });
    }

    fn queue_def(&self, id: u32) -> Option<&QueueDef> {
        self.settings.queues.iter().find(|q| q.id == id)
    }

    fn max_at_once_of(&self, id: u32) -> u32 {
        match self.queue_def(id).map_or(0, |q| q.schedule.max_at_once) {
            0 => self.settings.max_at_once,
            n => n,
        }
    }

    /// Starts and stops queues when their time comes; called once for every new clock minute.
    pub(super) fn run_schedules(&mut self, minute: &str) {
        use chrono::Datelike;
        // 0 is Saturday, the first day of the week in the day boxes
        let day = (chrono::Local::now().weekday().num_days_from_sunday() + 1) % 7;
        for i in 0..self.settings.queues.len() {
            let q = &self.settings.queues[i];
            let id = q.id;
            let since = self.queue_started.get(&id).map(|t| (t.elapsed().as_secs() + 30) / 60);
            let start = q.schedule.should_start(minute, day, since);
            let stop = q.schedule.should_stop(minute);
            if start {
                if !q.schedule.periodic {
                    self.settings.queues[i].schedule.start_enabled = false;
                }
                sound::play(&self.settings.sounds.scheduler_start);
                self.start_queue_id(id);
            }
            if stop {
                sound::play(&self.settings.sounds.scheduler_stop);
                self.stop_queue_id(id);
            }
        }
    }

    /// Starts waiting files of every running queue, retries failed ones and finishes empty queues.
    pub(super) fn run_queues(&mut self) {
        for qid in self.queues_running.clone() {
            let max = self.max_at_once_of(qid);
            let retries = self.queue_def(qid).map_or(0, |q| if q.schedule.retry_enabled { q.schedule.retries } else { 0 });
            let mut running = 0;
            let mut paused = false;
            let mut waiting: Vec<Handle> = Vec::new();
            for h in &self.downloads {
                let d = h.d.lock().unwrap();
                if !d.in_queue || d.queue_id != qid {
                    continue;
                }
                if d.is_running() {
                    running += 1;
                } else if d.status == Status::Stopped && self.held.contains(&d.id) {
                    paused = true;
                } else if d.status == Status::Stopped || (d.status == Status::Error && self.retry_counts.get(&d.id).copied().unwrap_or(0) < retries) {
                    waiting.push(h.clone());
                }
            }
            waiting.sort_by_key(|h| std::cmp::Reverse(h.d.lock().unwrap().priority));
            if running == 0 && waiting.is_empty() {
                self.queues_running.remove(&qid);
                // A queue that had nothing to download, or was paused, must not shut the computer down
                if self.queues_worked.remove(&qid) && !paused {
                    self.queue_finished(qid);
                }
                continue;
            }
            for h in waiting.into_iter().take(max.saturating_sub(running) as usize) {
                let (id, failed) = { let d = h.d.lock().unwrap(); (d.id, d.status == Status::Error) };
                if failed {
                    *self.retry_counts.entry(id).or_insert(0) += 1;
                }
                self.queues_worked.insert(qid);
                engine::start(&h);
            }
        }
    }

    fn queue_finished(&mut self, id: u32) {
        let Some(s) = self.queue_def(id).map(|q| q.schedule.clone()) else { return };
        if s.open_enabled && !s.open_file.trim().is_empty() {
            open_in_shell(Path::new(s.open_file.trim()), false);
        }
        let power = s.power_enabled.then(|| AfterAll::POWER[usize::from(s.power_action).min(AfterAll::POWER.len() - 1)]);
        if s.disconnect {
            AfterAll::Disconnect.run(false);
        }
        if let Some(action) = power {
            self.power_countdown = Some((action, s.force, Instant::now()));
        } else if s.exit_app {
            self.exit_requested = true;
        }
    }

    /// Swaps the file with its neighbour in the same queue; the list order is the download order.
    fn move_in_queue(&mut self, queue: u32, selected: &HashSet<u64>, down: bool) {
        let slots: Vec<usize> = (0..self.downloads.len()).filter(|&i| { let d = self.downloads[i].d.lock().unwrap(); d.in_queue && d.queue_id == queue }).collect();
        let mut order: Vec<usize> = (0..slots.len()).collect();
        if down {
            order.reverse();
        }
        let is_selected = |list: &[Handle], i: usize| selected.contains(&list[i].d.lock().unwrap().id);
        for pos in order {
            let other = if down { pos + 1 } else { pos.wrapping_sub(1) };
            if other >= slots.len() || !is_selected(&self.downloads, slots[pos]) || is_selected(&self.downloads, slots[other]) {
                continue;
            }
            self.downloads.swap(slots[pos], slots[other]);
        }
    }

    pub(super) fn queue_window_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut w) = self.queue_window.take() else { return };
        if w.queue.is_some_and(|id| self.queue_def(id).is_none()) {
            w.queue = Some(MAIN_QUEUE_ID);
        }
        let mut open = true;
        let mut close = false;
        let closed = popup::dialog(ctx, "scheduler", tr("Scheduler"), 750.0, |ui| {
            // A fixed height: the vertical separator would otherwise grow with the window, and the window with it
            ui.allocate_ui_with_layout(egui::vec2(730.0, 460.0), egui::Layout::left_to_right(egui::Align::Min), |ui| {
                ui.vertical(|ui| {
                    ui.set_width(190.0);
                    ui.set_min_height(430.0);
                    ui.label(RichText::new(tr("Queues")).strong());
                    for q in self.settings.queues.clone() {
                        if ui.selectable_label(w.queue == Some(q.id), tr(&q.name)).clicked() {
                            w.queue = Some(q.id);
                            w.selected.clear();
                        }
                    }
                    if ui.selectable_label(w.queue.is_none(), tr("Download limit")).clicked() {
                        w.queue = None;
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button(tr("New queue")).clicked() {
                            self.queue_edit = Some((None, String::new()));
                        }
                        let removable = w.queue.filter(|id| *id != MAIN_QUEUE_ID);
                        if ui.add_enabled(removable.is_some(), egui::Button::new(tr("Delete"))).clicked() {
                            if let Some(id) = removable {
                                self.delete_queue(id);
                                w.queue = Some(MAIN_QUEUE_ID);
                            }
                        }
                    });
                });
                ui.separator();
                ui.vertical(|ui| {
                    ui.set_width(520.0);
                    match w.queue {
                        Some(id) => self.queue_page(ui, &mut w, id),
                        None => self.quota_page(ui),
                    }
                });
            });
            ui.separator();
            ui.horizontal(|ui| {
                let running = w.queue.is_some_and(|id| self.queues_running.contains(&id));
                if ui.add_enabled(w.queue.is_some() && !running, egui::Button::new(tr("Start now"))).clicked() {
                    if let Some(id) = w.queue {
                        self.start_queue_id(id);
                    }
                }
                if ui.add_enabled(running, egui::Button::new(tr("Stop"))).clicked() {
                    if let Some(id) = w.queue {
                        self.stop_queue_id(id);
                    }
                }
                if ui.button(tr("Help")).clicked() {
                    self.notice = Some(tr("Pick a queue, set its schedule and file order. Changes apply immediately."));
                }
                if ui.button(tr("Apply")).clicked() {
                    self.save_state();
                }
                close = ui.button(tr("Close")).clicked();
            });
        });
        if closed { open = false; }
        if open && !close {
            self.queue_window = Some(w);
        } else {
            self.save_state();
        }
    }

    fn queue_page(&mut self, ui: &mut egui::Ui, w: &mut QueueWindow, id: u32) {
        ui.label(RichText::new(tr(&self.settings.queue_name(id))).strong());
        ui.horizontal(|ui| {
            ui.selectable_value(&mut w.tab, QueueTab::Schedule, tr("Schedule"));
            ui.selectable_value(&mut w.tab, QueueTab::Files, tr("Files in the queue"));
            if ui.small_button(tr("Rename")).clicked() {
                self.queue_edit = Some((Some(id), self.settings.queue_name(id)));
            }
        });
        ui.separator();
        match w.tab {
            QueueTab::Schedule => {
                if let Some(q) = self.settings.queues.iter_mut().find(|q| q.id == id) {
                    schedule_page(ui, &mut q.schedule);
                }
            }
            QueueTab::Files => self.files_page(ui, w, id),
        }
    }

    fn files_page(&mut self, ui: &mut egui::Ui, w: &mut QueueWindow, id: u32) {
        let mut max = self.max_at_once_of(id);
        ui.horizontal(|ui| {
            ui.label(tr("Files downloaded at the same time"));
            if ui.add(egui::DragValue::new(&mut max).range(1..=20)).changed() {
                if let Some(q) = self.settings.queues.iter_mut().find(|q| q.id == id) {
                    q.schedule.max_at_once = max;
                }
            }
        });
        let rows: Vec<Download> = self.downloads.iter().map(|h| h.d.lock().unwrap().clone()).filter(|d| d.in_queue && d.queue_id == id).collect();
        egui::ScrollArea::vertical().max_height(290.0).auto_shrink([false, false]).show(ui, |ui| {
            egui::Grid::new("queue_files").num_columns(4).striped(true).min_col_width(70.0).show(ui, |ui| {
                for title in ["File Name", "Size", "Status", "Time left"] {
                    ui.label(RichText::new(tr(title)).strong());
                }
                ui.end_row();
                for d in &rows {
                    let selected = w.selected.contains(&d.id);
                    let mut name = egui::Button::new(&d.file_name).selected(selected).truncate();
                    if !selected {
                        name = name.fill(Color32::TRANSPARENT);
                    }
                    if ui.add_sized([240.0, 18.0], name).clicked() {
                        if !ui.input(|i| i.modifiers.command) {
                            w.selected.clear();
                            w.selected.insert(d.id);
                        } else if !w.selected.remove(&d.id) {
                            w.selected.insert(d.id);
                        }
                    }
                    ui.label(d.size.map(widgets::fmt_size).unwrap_or_default());
                    ui.label(status_text(d));
                    ui.label(d.time_left_secs().map(widgets::fmt_time_left).unwrap_or_default());
                    ui.end_row();
                }
            });
        });
        ui.horizontal(|ui| {
            let any = rows.iter().any(|d| w.selected.contains(&d.id));
            if ui.add_enabled(any, egui::Button::new("⬇")).on_hover_text(tr("Move down")).clicked() {
                self.move_in_queue(id, &w.selected, true);
            }
            if ui.add_enabled(any, egui::Button::new("⬆")).on_hover_text(tr("Move up")).clicked() {
                self.move_in_queue(id, &w.selected, false);
            }
            if ui.add_enabled(any, egui::Button::new("❌")).on_hover_text(tr("Remove from queue")).clicked() {
                for d in rows.iter().filter(|d| w.selected.contains(&d.id)) {
                    if let Some(h) = self.find(d.id) {
                        h.d.lock().unwrap().in_queue = false;
                    }
                }
                w.selected.clear();
            }
        });
    }

    fn quota_page(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new(tr("Download limit")).strong());
        ui.separator();
        let quota = &mut self.settings.quota;
        ui.checkbox(&mut quota.enabled, tr("Stop downloads after a data limit"));
        ui.add_enabled_ui(quota.enabled, |ui| {
            ui.horizontal(|ui| {
                ui.label(tr("Megabytes"));
                ui.add(egui::DragValue::new(&mut quota.megabytes).range(1..=1_000_000));
            });
            ui.horizontal(|ui| {
                ui.label(tr("In every period of (hours)"));
                ui.add(egui::DragValue::new(&mut quota.hours).range(1..=720));
            });
        });
    }
}

fn time_field(ui: &mut egui::Ui, text: &mut String) {
    ui.add(egui::TextEdit::singleline(text).desired_width(60.0));
    if !valid_time(text) {
        ui.colored_label(Color32::RED, tr("use HH:MM"));
    }
}

fn schedule_page(ui: &mut egui::Ui, s: &mut QueueSchedule) {
    ui.horizontal(|ui| {
        ui.radio_value(&mut s.periodic, false, tr("One-time download"));
        ui.radio_value(&mut s.periodic, true, tr("Periodic synchronization"));
    });
    ui.checkbox(&mut s.start_on_launch, tr("Start downloading when the program starts"));
    ui.separator();
    ui.horizontal(|ui| {
        ui.checkbox(&mut s.start_enabled, tr("Start download at"));
        time_field(ui, &mut s.start_at);
    });
    ui.add_enabled_ui(s.periodic, |ui| {
        ui.horizontal(|ui| {
            ui.checkbox(&mut s.repeat_enabled, tr("Start again every"));
            ui.add(egui::DragValue::new(&mut s.repeat_hours).range(0..=168));
            ui.label(tr("hours"));
            ui.add(egui::DragValue::new(&mut s.repeat_minutes).range(0..=59));
            ui.label(tr("minutes"));
        });
        ui.horizontal_wrapped(|ui| {
            for (i, name) in DAY_NAMES.iter().enumerate() {
                let mut on = s.days & (1 << i) != 0;
                if ui.checkbox(&mut on, tr(name)).changed() {
                    s.days ^= 1 << i;
                }
            }
        });
    });
    ui.separator();
    ui.horizontal(|ui| {
        ui.checkbox(&mut s.stop_enabled, tr("Stop download at"));
        time_field(ui, &mut s.stop_at);
    });
    ui.horizontal(|ui| {
        ui.checkbox(&mut s.retry_enabled, tr("Retries for files that failed"));
        ui.add(egui::DragValue::new(&mut s.retries).range(1..=100));
    });
    ui.separator();
    ui.checkbox(&mut s.open_enabled, tr("Open this file when the queue is done"));
    ui.add_enabled(s.open_enabled, egui::TextEdit::singleline(&mut s.open_file).desired_width(480.0));
    ui.checkbox(&mut s.disconnect, tr("Disconnect from the internet when done"));
    ui.checkbox(&mut s.exit_app, tr("Exit the program when done"));
    ui.horizontal(|ui| {
        ui.checkbox(&mut s.power_enabled, tr("Turn off the computer when done"));
        let current = usize::from(s.power_action).min(AfterAll::POWER.len() - 1);
        egui::ComboBox::from_id_salt("queue_power").selected_text(tr(AfterAll::POWER[current].label())).show_ui(ui, |ui| {
            for (i, action) in AfterAll::POWER.iter().enumerate() {
                ui.selectable_value(&mut s.power_action, i as u8, tr(action.label()));
            }
        });
    });
    ui.add_enabled(s.power_enabled, egui::Checkbox::new(&mut s.force, tr("Force running programs to close")));
}
