//! What the window shows.

use std::sync::Arc;

use eframe::egui::emath::GuiRounding;
use eframe::egui::text::{LayoutJob, TextFormat, TextWrapping};
use eframe::egui::text_selection::LabelSelectionState;
use eframe::egui::{
    self, Align, Align2, Button, CentralPanel, Color32, CursorIcon, FontId, Frame, Id, Key,
    KeyboardShortcut, Label, Layout, Margin, Modifiers, OpenUrl, Panel, Popup, Rect, Response,
    RichText, ScrollArea, Sense, Stroke, TextEdit, TextStyle, TextureHandle, Vec2,
};
use grammers_session::types::PeerRef;
use qrcodegen::QrCode;

use crate::backend::{Chat, Cmd, Event, Msg, Step};
use crate::{App, Screen, platform};

const RAIL: Color32 = Color32::from_rgb(0x14, 0x13, 0x1B);
const BACKGROUND: Color32 = Color32::from_rgb(0x1B, 0x1A, 0x24);
const FIELD: Color32 = Color32::from_rgb(0x2A, 0x28, 0x38);
const BUTTON: Color32 = Color32::from_rgb(0x3A, 0x37, 0x4E);
const BUBBLE: Color32 = Color32::from_rgb(0x3C, 0x34, 0x89);
const ACCENT: Color32 = Color32::from_rgb(0xAF, 0xA9, 0xEC);
const TEXT: Color32 = Color32::from_rgb(0xE6, 0xE4, 0xF0);
const WEAK: Color32 = Color32::from_rgb(0xA5, 0xA1, 0xBA);
/// Background and text of the circles that stand for chats.
const CIRCLES: [(Color32, Color32); 6] = [
    (Color32::from_rgb(0x7F, 0x77, 0xDD), RAIL),
    (
        Color32::from_rgb(0x71, 0x2B, 0x13),
        Color32::from_rgb(0xF5, 0xC4, 0xB3),
    ),
    (
        Color32::from_rgb(0x08, 0x50, 0x41),
        Color32::from_rgb(0x9F, 0xE1, 0xCB),
    ),
    (
        Color32::from_rgb(0x63, 0x38, 0x06),
        Color32::from_rgb(0xFA, 0xC7, 0x75),
    ),
    (
        Color32::from_rgb(0x72, 0x24, 0x3E),
        Color32::from_rgb(0xF4, 0xC0, 0xD1),
    ),
    (
        Color32::from_rgb(0x0C, 0x44, 0x7C),
        Color32::from_rgb(0xB5, 0xD4, 0xF4),
    ),
];

const EMOJI: [&str; 8] = ["👍", "❤", "🔥", "🎉", "😂", "😮", "😢", "👎"];

enum Action {
    Reply(i32, String),
    Edit(i32, String),
    Save(String),
    Delete(i32),
    Do(Cmd),
    Open(String),
}

pub fn style(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.style_mut_of(egui::Theme::Dark, |style| {
        for (kind, size) in [
            (TextStyle::Small, 11.0),
            (TextStyle::Body, 14.0),
            (TextStyle::Button, 14.0),
        ] {
            style.text_styles.insert(kind, FontId::proportional(size));
        }
        style.spacing.button_padding = egui::vec2(8.0, 4.0);
        let visuals = &mut style.visuals;
        visuals.panel_fill = BACKGROUND;
        visuals.window_fill = FIELD;
        visuals.window_stroke = Stroke::new(1.0, BUTTON);
        visuals.extreme_bg_color = FIELD;
        visuals.hyperlink_color = ACCENT;
        visuals.weak_text_color = Some(WEAK);
        visuals.selection.bg_fill = Color32::from_rgb(0x53, 0x4A, 0xB7);
        visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
        let widgets = &mut visuals.widgets;
        widgets.noninteractive.fg_stroke.color = TEXT;
        widgets.inactive.fg_stroke.color = TEXT;
        widgets.inactive.weak_bg_fill = BUTTON;
        for state in [
            &mut widgets.inactive,
            &mut widgets.hovered,
            &mut widgets.active,
            &mut widgets.open,
        ] {
            state.corner_radius = 8.into();
        }
        // Also marks what the keyboard is on.
        widgets.hovered.weak_bg_fill = BUTTON;
        widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
        widgets.active.weak_bg_fill = BUBBLE;
    });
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
        let find = Id::unique("find");
        let account = &mut self.account;
        let mut clicked = None;
        let mut cmd = None;
        let mut start = ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::K));
        if account.finding && ui.input(|i| i.key_pressed(Key::Escape)) {
            account.stop_finding();
        }
        let wide = account.finding;
        let frame = Frame::new()
            .fill(RAIL)
            .inner_margin(Margin::symmetric(6, 10));
        let panel = Panel::left("chats")
            .resizable(false)
            .show_separator_line(false);
        let panel = panel.exact_size(if wide { 280.0 } else { 64.0 });
        panel.frame(frame).show(ui, |ui| {
            let menu = Panel::bottom("menu").show_separator_line(false);
            menu.frame(Frame::NONE).show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(6.0);
                    let button = icon_button(ui, Icon::Menu, "Menu");
                    Popup::menu(&button).show(|ui| {
                        if ui.button("Log out").clicked() {
                            let question =
                                "Log out on this computer? You will need your phone to log in again.";
                            self.confirm = Some((question, "Log out", Cmd::LogOut));
                        }
                        if ui.button("Quit").clicked() {
                            platform::quit(ui.ctx());
                        }
                    });
                });
            });
            if wide {
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_button(ui, Icon::Close, "Close").clicked() {
                            account.stop_finding();
                        }
                        let edit = ui.add(
                            TextEdit::singleline(&mut account.filter)
                                .id(find)
                                .hint_text("Find a chat or person")
                                .margin(Margin::symmetric(10, 6))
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
                });
                if !account.filter.trim().is_empty()
                    && ui.button("Search all of Telegram").clicked()
                {
                    cmd = Some(Cmd::FindPeople(account.filter.trim().into()));
                }
            } else {
                ui.vertical_centered(|ui| {
                    start |= icon_button(ui, Icon::Search, "Find a chat or person (Ctrl+K)").clicked();
                });
            }
            ui.add_space(6.0);

            let filter = account.filter.trim().to_lowercase();
            let mut rows: Vec<&Chat> = account.chats.iter().collect();
            rows.retain(|c| c.name.to_lowercase().contains(&filter));
            let new = |p: &&Chat| !account.chats.iter().any(|c| c.peer.id == p.peer.id);
            rows.extend(account.people.iter().filter(new));
            let open = account.open.as_ref().map(|(peer, _)| peer.id);
            ui.spacing_mut().item_spacing.y = 0.0;
            let list = ScrollArea::vertical().auto_shrink(false);
            list.show_rows(ui, ROW, rows.len(), |ui, range| {
                for chat in &rows[range] {
                    if chat_row(ui, chat, open == Some(chat.peer.id), wide).clicked() {
                        clicked = Some((chat.peer, chat.name.clone()));
                    }
                }
            });
        });
        if start {
            account.finding = true;
            ui.memory_mut(|m| m.request_focus(find));
        }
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
            let read = |m: &Msg| m.id <= read_by_them;
            let from_same = |a: &Msg, b: &Msg| (a.out, &a.sender) == (b.out, &b.sender);
            column(ui, |ui| {
                for (i, msg) in msgs.iter().enumerate() {
                    if let Some(sender) = &msg.sender
                        && (i == 0 || !from_same(&msgs[i - 1], msg))
                    {
                        ui.colored_label(ACCENT, sender);
                    }
                    // One time below messages that came right after each other.
                    let last = msgs.get(i + 1).is_none_or(|next| {
                        !from_same(next, msg) || next.time != msg.time || read(next) != read(msg)
                    });
                    let state = last.then(|| read(msg));
                    let photo = photos.get(&msg.id).cloned();
                    if message_ui(ui, peer, msg, state, &photo, actions) {
                        photos.insert(msg.id, None);
                    }
                }
            });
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
                    ui.vertical_centered(|ui| {
                        if thread.loading {
                            ui.weak("Loading…");
                        } else if !thread.complete && ui.button("Load older messages").clicked() {
                            thread.loading = true;
                            let before = thread.msgs.first().map_or(0, |m| m.id);
                            actions.push(Action::Do(Cmd::Load { peer, before }));
                        }
                    });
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
        let search = Id::unique("search");
        let account = &mut self.account;
        let mut start = ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F));
        if account.searching && ui.input(|i| i.key_pressed(Key::Escape)) {
            account.stop_searching();
        }
        let frame = Frame::new().inner_margin(Margin::symmetric(16, 8));
        let panel = Panel::top("header").show_separator_line(false);
        panel.frame(frame).show(ui, |ui| {
            let title = Label::new(RichText::new(name).size(16.0).strong()).truncate();
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let right = ui.max_rect().right();
                    if !account.searching {
                        start |=
                            icon_button(ui, Icon::Search, "Search in this chat (Ctrl+F)").clicked();
                        // As much room on the left keeps the name in the middle.
                        let mut rest = ui.available_rect_before_wrap();
                        rest.min.x += right - rest.max.x;
                        ui.put(rest, title);
                        return;
                    }
                    let close = ui.button("Close search").clicked();
                    let edit = ui.add(
                        TextEdit::singleline(&mut account.query)
                            .id(search)
                            .hint_text("Search in this chat")
                            .margin(Margin::symmetric(10, 5))
                            .desired_width(160.0),
                    );
                    let enter = ui.input(|i| i.key_pressed(Key::Enter));
                    if edit.lost_focus() && enter && !account.query.trim().is_empty() {
                        let query = account.query.trim().to_string();
                        actions.push(Action::Do(Cmd::SearchChat(peer, query)));
                    }
                    if let Some(results) = &account.results {
                        ui.weak(format!("{} found", results.len()));
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(title));
                    if close {
                        account.stop_searching();
                    }
                });
            });
        });
        if start {
            account.searching = true;
            ui.memory_mut(|m| m.request_focus(search));
        }
    }

    fn composer_ui(&mut self, ui: &mut egui::Ui, peer: PeerRef, actions: &mut Vec<Action>) {
        let events = self.ui.clone();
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
        let frame = Frame::new().inner_margin(Margin::symmetric(0, 12));
        let panel = Panel::bottom("composer").show_separator_line(false);
        let field = Frame::new().fill(FIELD).corner_radius(12);
        let field = field.inner_margin(Margin::symmetric(12, 6));
        let content = |ui: &mut egui::Ui| {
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
                    ui.add(
                        Label::new(RichText::new(format!("Reply to: {snippet}")).weak()).truncate(),
                    );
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
            let editing = thread.compose.edit.is_some();
            let row = |ui: &mut egui::Ui| {
                let send = icon_button(ui, Icon::Send, "Send (Enter)").clicked();
                if cfg!(windows)
                    && !editing
                    && icon_button(ui, Icon::Attach, "Attach files").clicked()
                {
                    platform::pick_files(move |files| events.send(Event::Picked(peer.id, files)));
                }
                let edit = TextEdit::multiline(&mut thread.compose.text)
                    .id_salt(peer.id)
                    .hint_text("Message")
                    .frame(Frame::NONE)
                    .desired_rows(1)
                    .desired_width(f32::INFINITY)
                    .return_key(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter));
                (ui.add(edit), send)
            };
            let row = ui.horizontal(|ui| ui.with_layout(Layout::right_to_left(Align::Center), row));
            let (edit, send) = row.inner.inner;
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
            if something && (send || (edit.has_focus() && enter)) {
                account.focus_composer = true;
                thread.sending += 1;
                let message = std::mem::take(&mut thread.compose);
                if message.edit.is_some() {
                    thread.end_edit();
                }
                actions.push(Action::Do(Cmd::Send(peer, message)));
            }
        };
        panel
            .frame(frame)
            .show(ui, |ui| column(ui, |ui| field.show(ui, content)));
    }
}

enum Icon {
    Search,
    Close,
    Menu,
    Attach,
    Send,
}

/// `name` tells people and screen readers what the icon does.
fn icon_button(ui: &mut egui::Ui, icon: Icon, name: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, true, name));
    let painter = ui.painter();
    if response.hovered() || response.has_focus() {
        painter.rect_filled(rect, 8, BUTTON);
    }
    let color = if matches!(icon, Icon::Send) {
        ACCENT
    } else {
        TEXT
    };
    let stroke = Stroke::new(1.6, color);
    let line = |points: &[[f32; 2]]| {
        let points = points.iter().map(|p| rect.center() + Vec2::from(*p));
        painter.line(points.collect(), stroke);
    };
    match icon {
        Icon::Search => {
            painter.circle_stroke(rect.center() - Vec2::splat(1.5), 5.5, stroke);
            line(&[[2.5, 2.5], [7.0, 7.0]]);
        }
        Icon::Close => {
            line(&[[-5.0, -5.0], [5.0, 5.0]]);
            line(&[[-5.0, 5.0], [5.0, -5.0]]);
        }
        Icon::Menu => {
            for y in [-5.0, 0.0, 5.0] {
                line(&[[-7.0, y], [7.0, y]]);
            }
        }
        Icon::Attach => line(&[
            [4.5, -3.0],
            [4.5, 3.5],
            [3.0, 6.5],
            [0.0, 7.7],
            [-3.0, 6.5],
            [-4.5, 3.5],
            [-4.5, -4.0],
            [-3.5, -6.5],
            [-1.4, -7.5],
            [0.7, -6.5],
            [1.7, -4.0],
            [1.7, 2.5],
            [0.0, 4.2],
            [-1.7, 2.5],
            [-1.7, -3.0],
        ]),
        Icon::Send => {
            line(&[[0.0, 7.0], [0.0, -7.0]]);
            line(&[[-5.5, -1.5], [0.0, -7.0], [5.5, -1.5]]);
        }
    }
    response.on_hover_text(name)
}

/// Keeps lines short enough to read in wide windows.
fn column<R>(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let mut rect = ui.available_rect_before_wrap();
    let side = ((rect.width() - 680.0) / 2.0).max(16.0);
    rect.min.x += side;
    rect.max.x -= side;
    let builder = egui::UiBuilder::new().max_rect(rect);
    ui.scope_builder(builder, content).inner
}

pub fn initials(name: &str) -> String {
    let words = name.split_whitespace();
    let letters = words.filter_map(|word| word.chars().find(|c| c.is_alphanumeric()));
    let initials: String = letters.take(2).flat_map(char::to_uppercase).collect();
    match initials.is_empty() {
        true => name.chars().take(1).collect(),
        false => initials,
    }
}

const ROW: f32 = 52.0;

/// A circle with the initials, and the name next to it if there is room.
fn chat_row(ui: &mut egui::Ui, chat: &Chat, open: bool, wide: bool) -> Response {
    let size = egui::vec2(ui.available_width(), ROW);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| {
        let label = match chat.unread {
            0 => chat.name.clone(),
            n => format!("{}, {n} unread", chat.name),
        };
        egui::WidgetInfo::selected(egui::accesskit::Role::Button, true, open, label)
    });
    let painter = ui.painter();
    if response.hovered() || (open && wide) {
        painter.rect_filled(rect, 10, FIELD);
    }
    let center = rect.left_center() + egui::vec2(ROW / 2.0, 0.0);
    let id = chat.peer.id.bare_id().unwrap_or(0);
    let (fill, text) = CIRCLES[id.unsigned_abs() as usize % CIRCLES.len()];
    painter.circle_filled(center, 19.0, fill);
    if open || response.has_focus() {
        painter.circle_stroke(center, 22.0, Stroke::new(2.0, ACCENT));
    }
    let (middle, font) = (Align2::CENTER_CENTER, FontId::proportional(14.0));
    painter.text(center, middle, initials(&chat.name), font.clone(), text);
    if chat.unread > 0 {
        let count = match chat.unread {
            100.. => "99+".into(),
            n => n.to_string(),
        };
        let count = painter.layout_no_wrap(count, FontId::proportional(11.0), RAIL);
        let size = egui::vec2((count.size().x + 8.0).max(16.0), 16.0);
        let badge = Rect::from_center_size(center + egui::vec2(15.0, -15.0), size);
        // The outline separates it from the circle.
        painter.rect_filled(badge.expand(2.0), 10, RAIL);
        painter.rect_filled(badge, 8, ACCENT);
        painter.galley(badge.center() - count.size() / 2.0, count, RAIL);
    }
    if !wide {
        return response.on_hover_text(&chat.name);
    }
    let left = rect.left() + ROW + 4.0;
    let mut name = LayoutJob::simple_singleline(chat.name.clone(), font, TEXT);
    name.wrap = TextWrapping::truncate_at_width(rect.right() - 8.0 - left);
    let name = painter.layout_job(name);
    painter.galley(
        egui::pos2(left, rect.center().y - name.size().y / 2.0),
        name,
        TEXT,
    );
    response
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

/// `read` is `None` if the time stands below a later message. Returns whether the photo should start loading.
fn message_ui(
    ui: &mut egui::Ui,
    peer: PeerRef,
    msg: &Msg,
    read: Option<bool>,
    photo: &Option<Option<TextureHandle>>,
    actions: &mut Vec<Action>,
) -> bool {
    let (align, color) = match msg.out {
        true => (Align::Max, Color32::WHITE),
        false => (Align::Min, TEXT),
    };
    let frame = match msg.out {
        true => Frame::new()
            .fill(BUBBLE)
            .corner_radius(12)
            .inner_margin(Margin::symmetric(12, 8)),
        false => Frame::NONE,
    };
    let mut load_photo = false;
    ui.push_id(msg.id, |ui| {
        ui.with_layout(Layout::top_down(align), |ui| {
            let content = frame.show(ui, |ui| {
                ui.set_max_width(ui.available_width() * 0.8);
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
            });
            let rect = content.response.rect;
            // Next to the message, where it takes no room from the text.
            let x = match msg.out {
                true => rect.left() - 32.0,
                false => rect.right() + 4.0,
            };
            let area = Rect::from_min_size(egui::pos2(x, rect.top()), Vec2::new(28.0, 22.0));
            let button = ui.interact(area, ui.scope_id().with("menu"), Sense::click());
            button.widget_info(|| {
                egui::WidgetInfo::labeled(egui::accesskit::Role::Button, true, "Message menu")
            });
            let open = Popup::menu(&button).show(|ui| menu_ui(ui, peer, msg, actions));
            let used = open.is_some() || button.hovered() || button.has_focus();
            let row = Rect::from_x_y_ranges(ui.max_rect().x_range(), rect.y_range());
            if used || ui.rect_contains_pointer(row) {
                let painter = ui.painter();
                painter.rect_filled(area, 8, if used { BUTTON } else { FIELD });
                let font = FontId::proportional(16.0);
                painter.text(area.center(), Align2::CENTER_CENTER, "⋯", font, TEXT);
            }
            if let Some(read) = read {
                let (ticks, meaning) = match (msg.out, read) {
                    (false, _) => ("", ""),
                    (_, true) => ("  ✓✓", "Read"),
                    (_, false) => ("  ✓", "Sent"),
                };
                let time = RichText::new(format!("{}{ticks}", msg.time)).small().weak();
                let time = ui.label(time);
                if msg.out {
                    time.on_hover_text(meaning);
                }
                ui.add_space(8.0);
            }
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
