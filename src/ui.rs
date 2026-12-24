//! What the window shows.

use std::sync::Arc;

use eframe::egui::emath::GuiRounding;
use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::text_selection::LabelSelectionState;
use eframe::egui::{
    self, Align, Button, CentralPanel, Color32, CursorIcon, Frame, Key, KeyboardShortcut, Label,
    Layout, Modifiers, OpenUrl, Panel, RichText, ScrollArea, Sense, Stroke, TextEdit, TextStyle,
    TextureHandle,
};
use grammers_session::types::PeerRef;
use qrcodegen::QrCode;

use crate::backend::{Chat, Cmd, Msg, Step};
use crate::{App, Screen, platform};

const EMOJI: [&str; 8] = ["👍", "❤", "🔥", "🎉", "😂", "😮", "😢", "👎"];

enum Action {
    Reply(i32, String),
    Edit(i32, String),
    Save(String),
    Delete(i32),
    Do(Cmd),
    Open(String),
}

impl App {
    pub fn window_ui(&mut self, ui: &mut egui::Ui) {
        if !self.error.is_empty() {
            Panel::top("error").show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(ui.visuals().error_fg_color, &self.error);
                    if ui.button("Dismiss").clicked() {
                        self.error.clear();
                    }
                });
            });
        }
        if let Some((text, path)) = &self.notice {
            let mut close = false;
            Panel::top("notice").show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(text);
                    if let Some(path) = path
                        && ui.button("Show in folder").clicked()
                    {
                        platform::show_in_folder(path);
                        close = true;
                    }
                    close |= ui.button("Dismiss").clicked();
                });
            });
            if close {
                self.notice = None;
            }
        }
        if let Some((question, button, _)) = &self.confirm {
            let mut confirmed = false;
            let dialog = egui::Modal::new(egui::Id::unique("confirm")).show(ui.ctx(), |ui| {
                ui.set_max_width(300.0);
                ui.label(*question);
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    confirmed = ui.button(*button).clicked();
                    if confirmed || ui.button("Cancel").clicked() {
                        ui.close();
                    }
                });
            });
            if dialog.should_close()
                && let Some((_, _, cmd)) = self.confirm.take()
                && confirmed
            {
                self.send(cmd);
            }
        }
        match self.screen {
            Screen::Chats => {
                self.list_ui(ui);
                self.chat_ui(ui);
            }
            _ => {
                CentralPanel::default().show(ui, |ui| self.login_ui(ui));
            }
        }
    }

    fn login_ui(&mut self, ui: &mut egui::Ui) {
        let Screen::Ask(step) = &self.screen else {
            ui.centered_and_justified(|ui| ui.label("Connecting…"));
            return;
        };
        let hint;
        let (title, fields): (&str, &[&str]) = match step {
            Step::Api => ("Telegram API key", &["api_id", "api_hash"]),
            Step::Qr(_) => ("Log in with your phone", &[]),
            Step::Phone => ("Log in", &["Phone number, with country code"]),
            Step::Code => ("Log in", &["Code Telegram sent you"]),
            Step::Password(h) => {
                hint = format!("Two-step password (hint: {h})");
                ("Log in", &[hint.as_str()])
            }
        };
        let (is_api, is_password) = (*step == Step::Api, matches!(step, Step::Password(_)));
        let back_label = match step {
            Step::Api => None,
            Step::Qr(_) => Some("Use phone number instead"),
            Step::Phone => Some("Use QR code instead"),
            Step::Code | Step::Password(_) => Some("Back"),
        };
        let mut submit = false;
        let mut back = false;
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.15);
            ui.heading(title);
            if is_api {
                ui.label("Create a free key once, then paste it here:");
                ui.hyperlink("https://my.telegram.org/apps");
            }
            if let Step::Qr(code) = step {
                ui.label("In Telegram on your phone, open Settings > Devices > Link Desktop Device, then scan:");
                ui.add_space(12.0);
                qr_ui(ui, code);
            }
            for (name, value) in fields.iter().zip(&mut self.input) {
                ui.add_space(8.0);
                let label = ui.label(*name);
                let edit = ui
                    .add(TextEdit::singleline(value).password(is_password))
                    .labelled_by(label.id);
                submit |= edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if ui.memory(|m| m.focused().is_none()) && !submit {
                    edit.request_focus();
                }
            }
            ui.add_space(12.0);
            submit |= !fields.is_empty() && ui.button("Continue").clicked();
            back = back_label.is_some_and(|label| ui.button(label).clicked());
        });
        let [a, b] = &mut self.input;
        if back || (submit && !a.is_empty()) {
            let (a, b) = (std::mem::take(a), std::mem::take(b));
            self.error.clear();
            self.screen = Screen::Connecting;
            self.send(Cmd::Input(match (back, is_api) {
                (true, _) => String::new(),
                (_, true) => format!("{a}:{b}"),
                _ => a,
            }));
        }
    }

    fn list_ui(&mut self, ui: &mut egui::Ui) {
        const ROW: f32 = 32.0;
        let account = &mut self.account;
        let mut clicked = None;
        let mut cmd = None;
        Panel::left("chats").default_size(240.0).show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.menu_button("Menu", |ui| {
                    if ui.button("Log out").clicked() {
                        let question =
                            "Log out on this computer? You will need your phone to log in again.";
                        self.confirm = Some((question, "Log out", Cmd::LogOut));
                    }
                    if ui.button("Quit").clicked() {
                        platform::quit(ui.ctx());
                    }
                });
                let edit = ui.add(
                    TextEdit::singleline(&mut account.filter)
                        .hint_text("Find a chat or person")
                        .desired_width(f32::INFINITY),
                );
                if edit.changed() {
                    account.people.clear();
                }
                let enter = ui.input(|i| i.key_pressed(Key::Enter));
                if edit.lost_focus() && enter && !account.filter.trim().is_empty() {
                    cmd = Some(Cmd::FindPeople(account.filter.trim().into()));
                }
            });
            if !account.filter.trim().is_empty() && ui.button("Search all of Telegram").clicked() {
                cmd = Some(Cmd::FindPeople(account.filter.trim().into()));
            }
            ui.add_space(4.0);

            let filter = account.filter.trim().to_lowercase();
            let mut rows: Vec<&Chat> = account.chats.iter().collect();
            rows.retain(|c| c.name.to_lowercase().contains(&filter));
            let new = |p: &&Chat| !account.chats.iter().any(|c| c.peer.id == p.peer.id);
            rows.extend(account.people.iter().filter(new));
            let open = account.open.as_ref().map(|(peer, _)| peer.id);
            let list = ScrollArea::vertical().auto_shrink(false);
            list.show_rows(ui, ROW, rows.len(), |ui, range| {
                for chat in &rows[range] {
                    let unread = match chat.unread {
                        0 => String::new(),
                        n => n.to_string(),
                    };
                    let row = Button::selectable(open == Some(chat.peer.id), &chat.name)
                        .right_text(RichText::new(unread).strong())
                        .truncate()
                        .min_size(egui::vec2(ui.available_width(), ROW));
                    if ui.add(row).clicked() {
                        clicked = Some((chat.peer, chat.name.clone()));
                    }
                }
            });
        });
        if let Some(cmd) = cmd {
            self.send(cmd);
        }
        if let Some((peer, name)) = clicked {
            self.open_chat(peer, name);
        }
    }

    fn chat_ui(&mut self, ui: &mut egui::Ui) {
        let Some((peer, name)) = self.account.open.clone() else {
            CentralPanel::default().show(ui, |ui| {
                ui.centered_and_justified(|ui| ui.label("Pick a chat"))
            });
            return;
        };
        let mut read_by_them = 0;
        let focused = ui.input(|i| i.focused);
        if let Some(chat) = self.account.chat(peer.id) {
            read_by_them = chat.read_by_them;
            if focused && chat.unread > 0 {
                chat.unread = 0;
                self.send(Cmd::Read(peer));
            }
        }

        let mut actions = Vec::new();
        self.header_ui(ui, peer, &name, &mut actions);
        self.composer_ui(ui, peer, &mut actions);

        let account = &mut self.account;
        let thread = account.threads.entry(peer.id).or_default();
        let photos = &mut account.photos;
        let mut show = |ui: &mut egui::Ui, msgs: &[Msg], actions: &mut Vec<Action>| {
            for msg in msgs {
                let photo = photos.get(&msg.id).cloned();
                if message_ui(ui, peer, msg, msg.id <= read_by_them, &photo, actions) {
                    photos.insert(msg.id, None);
                }
            }
        };
        CentralPanel::default().show(ui, |ui| {
            if let Some(results) = &account.results {
                ScrollArea::vertical()
                    .id_salt("results")
                    .auto_shrink(false)
                    .stick_to_bottom(true)
                    .show(ui, |ui| show(ui, results, &mut actions));
                return;
            }
            // shortcut: lays out every loaded message each frame, virtualize if long scrollbacks get slow
            ScrollArea::vertical()
                .id_salt(peer.id)
                .auto_shrink(false)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    if thread.loading {
                        ui.weak("Loading…");
                    } else if !thread.complete && ui.button("Load older messages").clicked() {
                        thread.loading = true;
                        let before = thread.msgs.first().map_or(0, |m| m.id);
                        actions.push(Action::Do(Cmd::Load { peer, before }));
                    }
                    show(ui, &thread.msgs, &mut actions);
                    thread.height = ui.min_rect().height();
                    if let Some(before) = thread.height_before.take() {
                        ui.scroll_with_delta_animation(
                            egui::vec2(0.0, before - thread.height),
                            egui::style::ScrollAnimation::none(),
                        );
                    }
                });
        });

        for action in actions {
            match action {
                Action::Do(cmd) => self.send(cmd),
                Action::Delete(id) => {
                    let question = "Delete this message for everyone?";
                    self.confirm = Some((question, "Delete", Cmd::Delete(peer, id)));
                }
                Action::Open(url) => ui.ctx().open_url(OpenUrl::new_tab(url)),
                Action::Save(name) => self.notice = Some((format!("Saving {name}…"), None)),
                Action::Reply(id, snippet) => {
                    let thread = self.account.threads.entry(peer.id).or_default();
                    if thread.compose.edit.is_some() {
                        thread.end_edit();
                    }
                    thread.compose.reply_to = Some((id, snippet));
                    self.account.focus_composer = true;
                }
                Action::Edit(id, text) => {
                    let thread = self.account.threads.entry(peer.id).or_default();
                    if thread.compose.edit.is_none() {
                        thread.stash = Some(std::mem::take(&mut thread.compose));
                    }
                    thread.compose.text = text;
                    thread.compose.edit = Some(id);
                    self.account.focus_composer = true;
                }
            }
        }
    }

    fn header_ui(
        &mut self,
        ui: &mut egui::Ui,
        peer: PeerRef,
        name: &str,
        actions: &mut Vec<Action>,
    ) {
        let account = &mut self.account;
        Panel::top("header").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if account.results.is_some() && ui.button("Close search").clicked() {
                        account.results = None;
                        account.query.clear();
                    }
                    let edit = ui.add(
                        TextEdit::singleline(&mut account.query)
                            .hint_text("Search in this chat")
                            .desired_width(150.0),
                    );
                    let enter = ui.input(|i| i.key_pressed(Key::Enter));
                    if edit.lost_focus() && enter && !account.query.trim().is_empty() {
                        let query = account.query.trim().to_string();
                        actions.push(Action::Do(Cmd::SearchChat(peer, query)));
                    }
                    if let Some(results) = &account.results {
                        ui.weak(format!("{} found", results.len()));
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(Label::new(RichText::new(name).strong()).truncate());
                    });
                });
            });
            ui.add_space(4.0);
        });
    }

    fn composer_ui(&mut self, ui: &mut egui::Ui, peer: PeerRef, actions: &mut Vec<Action>) {
        let account = &mut self.account;
        let thread = account.threads.entry(peer.id).or_default();
        let dropped: Vec<_> = ui.input(|i| {
            let files = i.raw.dropped_files.iter();
            files.map(|f| f.path().to_path_buf()).collect()
        });
        if !dropped.is_empty() && thread.compose.edit.is_none() {
            let files = dropped.into_iter().filter(|p| p.is_file());
            thread.compose.files.extend(files);
            account.focus_composer = true;
        }
        Panel::bottom("composer").show(ui, |ui| {
            ui.add_space(4.0);
            if ui.input(|i| !i.raw.hovered_files.is_empty()) {
                ui.strong("Drop files here to send them");
            }
            if thread.sending > 0 {
                ui.weak("Sending…");
            }
            if thread.compose.edit.is_some() {
                ui.horizontal(|ui| {
                    ui.weak("Editing your message");
                    if ui.small_button("Cancel").clicked() {
                        thread.end_edit();
                    }
                });
            }
            if let Some((_, snippet)) = &thread.compose.reply_to {
                let mut cancel = false;
                ui.horizontal(|ui| {
                    cancel = ui.small_button("Cancel").clicked();
                    ui.add(Label::new(RichText::new(format!("Reply to: {snippet}")).weak()).truncate());
                });
                if cancel {
                    thread.compose.reply_to = None;
                }
            }
            thread.compose.files.retain(|path| {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let remove = |ui: &mut egui::Ui| {
                    let remove = ui.small_button("Remove").clicked();
                    ui.add(Label::new(name).truncate());
                    remove
                };
                !ui.horizontal(remove).inner
            });
            let edit = ui.add(
                TextEdit::multiline(&mut thread.compose.text)
                    .id_salt(peer.id)
                    .hint_text("Message (Enter sends, Shift+Enter adds a line)")
                    .desired_rows(1)
                    .desired_width(f32::INFINITY)
                    .return_key(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter)),
            );
            if std::mem::take(&mut account.focus_composer) {
                edit.request_focus();
            }
            let enter = ui.input(|i| {
                i.events.iter().any(|e| {
                    matches!(e, egui::Event::Key { key: Key::Enter, pressed: true, modifiers, .. } if !modifiers.shift)
                })
            });
            let compose = &thread.compose;
            let something = !compose.text.trim().is_empty() || !compose.files.is_empty();
            if edit.has_focus() && enter && something {
                thread.sending += 1;
                let message = std::mem::take(&mut thread.compose);
                if message.edit.is_some() {
                    thread.end_edit();
                }
                actions.push(Action::Do(Cmd::Send(peer, message)));
            }
            ui.add_space(4.0);
        });
    }
}

/// Always dark on white with a four module margin, scanners need both.
fn qr_ui(ui: &mut egui::Ui, code: &QrCode) {
    let modules = code.size() + 8;
    let pixels = ui.pixels_per_point();
    let module = (280.0 * pixels / modules as f32).floor() / pixels;
    let side = egui::Vec2::splat(module * modules as f32);
    let (rect, _) = ui.allocate_exact_size(side, egui::Sense::hover());
    // Squares starting between pixels leave seams that scanners trip over.
    let rect = rect.round_to_pixels(pixels);
    ui.painter().rect_filled(rect, 0, Color32::WHITE);
    for y in 0..code.size() {
        for x in (0..code.size()).filter(|&x| code.get_module(x, y)) {
            let min = rect.min + egui::vec2((x + 4) as f32, (y + 4) as f32) * module;
            let dot = egui::Rect::from_min_size(min, egui::Vec2::splat(module));
            ui.painter().rect_filled(dot, 0, Color32::BLACK);
        }
    }
}

/// Returns whether the photo should start loading.
fn message_ui(
    ui: &mut egui::Ui,
    peer: PeerRef,
    msg: &Msg,
    read: bool,
    photo: &Option<Option<TextureHandle>>,
    actions: &mut Vec<Action>,
) -> bool {
    let (align, fill, color) = if msg.out {
        let selection = ui.visuals().selection;
        (Align::Max, selection.bg_fill, selection.stroke.color)
    } else {
        let visuals = ui.visuals();
        (
            Align::Min,
            visuals.faint_bg_color,
            visuals.strong_text_color(),
        )
    };
    let mut load_photo = false;
    ui.push_id(msg.id, |ui| {
        ui.with_layout(Layout::top_down(align), |ui| {
            ui.set_max_width(ui.available_width() * 0.98);
            let frame = Frame::new().fill(fill).corner_radius(8).inner_margin(8);
            frame.show(ui, |ui| {
                ui.set_max_width(ui.available_width() * 0.75);
                if let Some(sender) = &msg.sender {
                    ui.colored_label(ui.visuals().hyperlink_color, sender);
                }
                if let Some(quote) = &msg.quote {
                    let quote = RichText::new(format!("» {quote}")).italics().color(color);
                    ui.add(Label::new(quote).truncate());
                }
                if let Some((size, [w, h])) = &msg.photo {
                    let scale = (320.0 / w).min(320.0 / h).min(1.0);
                    let area = egui::vec2(w * scale, h * scale);
                    let (rect, response) = ui.allocate_exact_size(area, Sense::hover());
                    response.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::accesskit::Role::Image, true, "Photo")
                    });
                    if let Some(Some(texture)) = photo {
                        egui::Image::new(texture)
                            .corner_radius(4)
                            .paint_at(ui, rect);
                    } else {
                        ui.painter()
                            .rect_filled(rect, 4, ui.visuals().extreme_bg_color);
                        if photo.is_none() && ui.is_rect_visible(rect) {
                            load_photo = true;
                            let cmd = Cmd::Photo(peer.id, msg.id, size.clone());
                            actions.push(Action::Do(cmd));
                        }
                    }
                } else if let Some((media, name)) = &msg.file {
                    if ui.button(format!("Save {}", msg.tag)).clicked() {
                        actions.push(Action::Save(name.clone()));
                        actions.push(Action::Do(Cmd::Save(media.clone(), name.clone())));
                    }
                } else if !msg.tag.is_empty() {
                    ui.colored_label(color, &msg.tag);
                }
                if !msg.text.is_empty() {
                    text_ui(ui, msg, color, actions);
                }
                if !msg.reactions.is_empty() {
                    ui.horizontal(|ui| {
                        for r in &msg.reactions {
                            let text = format!("{} {}", r.emoji, r.count);
                            let known = !matches!(r.emoji.as_str(), "◆" | "⭐");
                            if ui
                                .add_enabled(known, Button::selectable(r.mine, text))
                                .clicked()
                            {
                                let new = (!r.mine).then(|| r.emoji.clone());
                                actions.push(Action::Do(Cmd::React(peer, msg.id, new)));
                            }
                        }
                    });
                }
                ui.horizontal(|ui| {
                    let time = RichText::new(&msg.time).small().color(color);
                    // The row runs right to left in our own bubbles.
                    if msg.out {
                        ui.menu_button("⋯", |ui| menu_ui(ui, peer, msg, actions));
                        let (ticks, meaning) = if read {
                            ("✓✓", "Read")
                        } else {
                            ("✓", "Sent")
                        };
                        ui.label(RichText::new(ticks).small().color(color))
                            .on_hover_text(meaning);
                        ui.label(time);
                    } else {
                        ui.label(time);
                        ui.menu_button("⋯", |ui| menu_ui(ui, peer, msg, actions));
                    }
                });
            });
        });
    });
    load_photo
}

fn menu_ui(ui: &mut egui::Ui, peer: PeerRef, msg: &Msg, actions: &mut Vec<Action>) {
    if ui.button("Reply").clicked() {
        actions.push(Action::Reply(msg.id, msg.snippet()));
    }
    ui.horizontal(|ui| {
        for emoji in EMOJI {
            if ui.small_button(emoji).clicked() {
                actions.push(Action::Do(Cmd::React(peer, msg.id, Some(emoji.into()))));
                ui.close();
            }
        }
    });
    if !msg.text.is_empty() && ui.button("Copy text").clicked() {
        ui.ctx().copy_text(msg.text.clone());
    }
    for (_, url) in &msg.links {
        if ui
            .add(Button::new(format!("Open {url}")).truncate())
            .clicked()
        {
            actions.push(Action::Open(url.clone()));
        }
    }
    if let Some((media, name)) = &msg.file
        && ui.button("Save to Downloads").clicked()
    {
        actions.push(Action::Save(name.clone()));
        actions.push(Action::Do(Cmd::Save(media.clone(), name.clone())));
    }
    if msg.out {
        if !msg.text.is_empty() {
            let edit = ui.add_enabled(!msg.formatted, Button::new("Edit"));
            if edit.clicked() {
                actions.push(Action::Edit(msg.id, msg.text.clone()));
            }
            edit.on_disabled_hover_text("Editing here would remove its formatting");
        }
        if ui.button("Delete").clicked() {
            actions.push(Action::Delete(msg.id));
        }
    }
}

/// Selectable text whose links can be clicked and show where they really lead.
fn text_ui(ui: &mut egui::Ui, msg: &Msg, color: Color32, actions: &mut Vec<Action>) {
    let plain = TextFormat::simple(TextStyle::Body.resolve(ui.style()), color);
    let link = TextFormat {
        underline: Stroke::new(1.0, color),
        ..plain.clone()
    };
    let mut job = LayoutJob::default();
    let mut end = 0;
    for (range, _) in &msg.links {
        // Overlapping links would repeat text.
        if range.start >= end {
            job.append(&msg.text[end..range.start], 0.0, plain.clone());
            job.append(&msg.text[range.clone()], 0.0, link.clone());
            end = range.end;
        }
    }
    job.append(&msg.text[end..], 0.0, plain);

    let mut label = Label::new(job).wrap().halign(Align::Min);
    if !msg.links.is_empty() {
        label = label.sense(Sense::click());
    }
    let (pos, galley, mut response) = label.layout_in_ui(ui);
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Label, true, &msg.text));
    if !ui.is_rect_visible(response.rect) {
        return;
    }
    if let Some(pointer) = response.hover_pos() {
        let index = galley.cursor_from_pos(pointer - pos).index.0;
        let byte = msg
            .text
            .char_indices()
            .nth(index)
            .map_or(msg.text.len(), |(b, _)| b);
        if let Some((_, url)) = msg.links.iter().find(|(range, _)| range.contains(&byte)) {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            if response.clicked() {
                actions.push(Action::Open(url.clone()));
            }
            response = response.on_hover_text_at_pointer(url);
        }
    }
    LabelSelectionState::label_text_selection(
        ui,
        &response,
        pos,
        Arc::clone(&galley),
        color,
        Stroke::NONE,
    );
}
