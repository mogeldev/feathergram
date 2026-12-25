//! What the window shows.

use std::sync::Arc;
use std::time::Instant;

use eframe::egui::emath::GuiRounding;
use eframe::egui::text::{CCursor, CCursorRange, LayoutJob, TextFormat, TextWrapping};
use eframe::egui::text_edit::TextEditState;
use eframe::egui::text_selection::LabelSelectionState;
use eframe::egui::{
    self, Align, Align2, Button, CentralPanel, Color32, CursorIcon, FontFamily, FontId, Frame, Id,
    Key, KeyboardShortcut, Label, Layout, Margin, Modifiers, OpenUrl, Panel, Popup, Rect, Response,
    RichText, ScrollArea, Sense, Stroke, TextEdit, TextStyle, TextureHandle, Vec2,
};
use grammers_client::media::Media;
use grammers_session::types::PeerRef;
use qrcodegen::QrCode;

use crate::backend::{Attachment, Chat, Cmd, Event, Kind, Msg, Picture, Place, Poll, Step};
use crate::markup::{self, Style};
use crate::{App, Open, Screen, Tab, platform};

const RAIL: Color32 = Color32::from_rgb(0x14, 0x13, 0x1B);
const BACKGROUND: Color32 = Color32::from_rgb(0x1B, 0x1A, 0x24);
const FIELD: Color32 = Color32::from_rgb(0x2A, 0x28, 0x38);
const BUTTON: Color32 = Color32::from_rgb(0x3A, 0x37, 0x4E);
const BUBBLE: Color32 = Color32::from_rgb(0x3C, 0x34, 0x89);
const ACCENT: Color32 = Color32::from_rgb(0xAF, 0xA9, 0xEC);
const TEXT: Color32 = Color32::from_rgb(0xE6, 0xE4, 0xF0);
const WEAK: Color32 = Color32::from_rgb(0xA5, 0xA1, 0xBA);

const EMOJI: [&str; 8] = ["👍", "❤", "🔥", "🎉", "😂", "😮", "😢", "👎"];

enum Action {
    Reply(i32, String),
    Forward(i32),
    Jump(i32),
    View(i32, Picture),
    Play(i32, Box<Media>),
    Edit(i32, String),
    Save(String),
    Delete(i32),
    Do(Cmd),
    Open(String),
}

fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

pub fn style(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let mut faces = fonts.families[&FontFamily::Proportional].clone();
    // There is no bold letter in the built-in font. Without this one bold text is only brighter.
    let folder = std::env::var("WINDIR").unwrap_or_default();
    if let Ok(font) = std::fs::read(format!("{folder}/Fonts/segoeuib.ttf")) {
        let font = egui::FontData::from_owned(font);
        fonts.font_data.insert("bold".into(), font.into());
        faces.insert(0, "bold".into());
    }
    fonts.families.insert(bold(), faces);
    ctx.set_fonts(fonts);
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
            {
                match cmd {
                    Some(cmd) if confirmed => self.send(cmd),
                    Some(_) => {}
                    None if confirmed => {
                        self.quit_anyway = true;
                        platform::quit(ui.ctx());
                    }
                    None => platform::stay(),
                }
            }
        }
        match self.screen {
            Screen::Chats => {
                self.list_ui(ui);
                self.chat_ui(ui);
                self.info_ui(ui);
                self.forward_ui(ui);
                self.viewer_ui(ui);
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
        let mut wanted = Vec::new();
        if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::K)) {
            ui.memory_mut(|m| m.request_focus(find));
        }
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            account.stop_finding();
        }
        let frame = Frame::new()
            .fill(RAIL)
            .inner_margin(Margin::symmetric(6, 10));
        let panel = Panel::left("chats").show_separator_line(false);
        let panel = panel.default_size(220.0);
        panel.frame(frame).show(ui, |ui| {
            let menu = Panel::bottom("menu").show_separator_line(false);
            menu.frame(Frame::NONE).show(ui, |ui| {
                ui.add_space(6.0);
                let button = icon_button(ui, Icon::Menu, "Menu");
                Popup::menu(&button).show(|ui| {
                    #[cfg(windows)]
                    {
                        let mut on = platform::starts_with_windows();
                        if ui.checkbox(&mut on, "Start with Windows").changed()
                            && let Err(e) = platform::start_with_windows(on)
                        {
                            self.error = e.to_string();
                        }
                    }
                    if ui.button("Log out").clicked() {
                        let question = match account.is_sending() {
                            true => "Messages are still being sent and would be lost. Log out anyway?",
                            false => "Log out on this computer? You will need your phone to log in again.",
                        };
                        self.confirm = Some((question, "Log out", Some(Cmd::LogOut)));
                    }
                    if ui.button("Quit").clicked() {
                        platform::quit(ui.ctx());
                    }
                });
            });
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
            let searching = !account.filter.trim().is_empty();
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if searching && (ui.button("Search all of Telegram").clicked() || enter) {
                cmd = Some(Cmd::FindPeople(account.filter.trim().into()));
            }
            ui.add_space(6.0);

            let archive = account.chats.iter().any(|c| c.archived);
            if account.tab == Tab::Archive && !archive {
                account.tab = Tab::All;
            }
            if !searching && (archive || !account.folders.is_empty()) {
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut account.tab, Tab::All, "All");
                    for (i, folder) in account.folders.iter().enumerate() {
                        ui.selectable_value(&mut account.tab, Tab::Folder(i), &folder.name);
                    }
                    if archive {
                        ui.selectable_value(&mut account.tab, Tab::Archive, "Archive");
                    }
                });
                ui.add_space(4.0);
            }

            let now = jiff::Timestamp::now().as_second();
            let filter = account.filter.trim().to_lowercase();
            let mut rows: Vec<&Chat> = account.chats.iter().collect();
            rows.retain(|c| match account.tab {
                _ if searching => c.name.to_lowercase().contains(&filter),
                Tab::All => !c.archived,
                Tab::Archive => c.archived,
                Tab::Folder(i) => account.folders[i].contains(c, account.is_muted(c, now)),
            });
            let new = |p: &&Chat| !account.chats.iter().any(|c| c.peer.id == p.peer.id);
            rows.extend(account.people.iter().filter(new));
            let open = account.open.as_ref().map(|o| o.peer.id);
            let list = ScrollArea::vertical().auto_shrink(false);
            list.show_rows(ui, ROW, rows.len(), |ui, range| {
                for chat in &rows[range] {
                    let thread = account.threads.get(&(chat.peer.id, 0));
                    let draft = thread.map_or("", |t| &t.draft).trim();
                    let is_open = open == Some(chat.peer.id);
                    let muted = account.is_muted(chat, now);
                    let known = account.avatars.get(&chat.peer.id);
                    if let (None, Some(photo)) = (known, chat.avatar) {
                        wanted.push((chat.peer, photo));
                    }
                    let row = Row {
                        name: &chat.name,
                        last: if draft.is_empty() || is_open {
                            &chat.last.1
                        } else {
                            draft
                        },
                        draft: !draft.is_empty() && !is_open,
                        date: chat.date,
                        unread: chat.unread,
                        quiet: muted,
                        open: is_open,
                        picture: Some(known.and_then(Option::as_ref)),
                    };
                    let row = row_ui(ui, &row);
                    if row.clicked() {
                        clicked = Some((chat.peer, chat.name.clone()));
                    }
                    row.context_menu(|ui| {
                        if let Some(new) = chat_menu(ui, chat, muted) {
                            cmd = Some(new);
                        }
                    });
                }
            });
        });
        self.load_avatars(wanted);
        if let Some(cmd) = cmd {
            self.send(cmd);
        }
        if let Some((peer, name)) = clicked {
            self.open_chat(peer, name, None);
        }
    }

    fn load_avatars(&mut self, wanted: Vec<(PeerRef, i64)>) {
        for (peer, photo) in wanted {
            self.account.avatars.insert(peer.id, None);
            self.send(Cmd::Avatar(peer, photo));
        }
    }

    fn chat_ui(&mut self, ui: &mut egui::Ui) {
        let Some(open) = self.account.open.clone() else {
            CentralPanel::default().show(ui, |ui| {
                ui.centered_and_justified(|ui| ui.label("Pick a chat"))
            });
            return;
        };
        let mut actions = Vec::new();
        self.header_ui(ui, &open, &mut actions);
        let peer = open.peer;
        let Some(place) = open.place() else {
            self.topics_ui(ui, &open);
            return;
        };
        let read_by_them = self.account.chat(peer.id).map_or(0, |c| c.read_by_them);
        // Not while old messages are shown, the new ones are not on screen then.
        if ui.input(|i| i.focused) && self.account.results.is_none() {
            self.mark_read(peer, place);
        }
        self.composer_ui(ui, peer, place, &mut actions);

        let account = &mut self.account;
        let thread = account.threads.entry(place).or_default();
        let photos = &mut account.photos;
        let (jump, found, voice) = (&mut account.jump, account.found, account.voice);
        let searching = account.searching;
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
                    let look = Look {
                        read: last.then(|| read(msg)),
                        photo: photos.get(&msg.id).cloned(),
                        voice: voice.filter(|v| v.0 == msg.id).map(|v| v.1),
                        found: found == Some(msg.id),
                        jump: jump.take_if(|id| *id == msg.id).is_some(),
                        link: searching,
                    };
                    if message_ui(ui, peer, msg, &look, actions) {
                        photos.insert(msg.id, None);
                    }
                }
            });
        };
        let mut leave = false;
        CentralPanel::default().show(ui, |ui| {
            if let Some(results) = &account.results {
                if !searching {
                    Panel::bottom("newest").show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            leave = ui.button("Back to the newest messages").clicked();
                        });
                    });
                }
                ScrollArea::vertical()
                    .id_salt(("results", found))
                    .auto_shrink(false)
                    .stick_to_bottom(searching)
                    .show(ui, |ui| show(ui, results, &mut actions));
                return;
            }
            // shortcut: lays out every loaded message each frame, virtualize if long scrollbacks get slow
            ScrollArea::vertical()
                .id_salt(place)
                .auto_shrink(false)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        if thread.loading {
                            ui.weak("Loading…");
                        } else if !thread.complete && ui.button("Load older messages").clicked() {
                            thread.loading = true;
                            let before = thread.msgs.first().map_or(0, |m| m.id);
                            actions.push(Action::Do(Cmd::Load {
                                peer,
                                topic: place.1,
                                before,
                            }));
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

        if leave {
            self.account.stop_searching();
        }

        for action in actions {
            match action {
                Action::Do(cmd) => self.send(cmd),
                Action::Forward(id) => self.account.forward = Some((peer, id, String::new())),
                Action::Jump(id) => {
                    let thread = &self.account.threads[&place];
                    if thread.msgs.iter().any(|m| m.id == id) {
                        self.account.stop_searching();
                        self.account.jump = Some(id);
                        ui.ctx().request_repaint();
                        self.account.found = Some(id);
                    } else {
                        self.send(Cmd::Around(peer, place.1, id));
                    }
                }
                Action::View(id, picture) => {
                    self.account.viewer = Some((id, None));
                    self.send(Cmd::View(peer, id, picture));
                }
                Action::Play(id, media) => {
                    let stop = self.account.voice.is_some_and(|v| v.0 == id);
                    self.account.stop_voice();
                    if !stop {
                        self.account.voice = Some((id, None));
                        self.send(Cmd::Voice(peer, id, media));
                    }
                }
                Action::Delete(id) => {
                    let question = "Delete this message for everyone?";
                    self.confirm = Some((question, "Delete", Some(Cmd::Delete(peer, id))));
                }
                Action::Open(url) => ui.ctx().open_url(OpenUrl::new_tab(url)),
                Action::Save(name) => self.notice = Some((format!("Saving {name}…"), None)),
                Action::Reply(id, snippet) => {
                    let thread = self.account.threads.entry(place).or_default();
                    if thread.compose.edit.is_some() {
                        thread.end_edit();
                    }
                    thread.compose.reply_to = Some((id, snippet));
                    self.account.focus_composer = true;
                }
                Action::Edit(id, text) => {
                    let thread = self.account.threads.entry(place).or_default();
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

    fn mark_read(&mut self, peer: PeerRef, place: Place) {
        let mut read = 0;
        let mut last = 0;
        if place.1 == 0 {
            if let Some(chat) = self.account.chat(peer.id) {
                read = std::mem::take(&mut chat.unread);
            }
        } else if let Some(msg) = self.account.threads.get(&place).and_then(|t| t.msgs.last()) {
            last = msg.id;
            if let Some(topic) = self.account.topic(place.0, place.1) {
                read = std::mem::take(&mut topic.unread);
            }
            if let Some(chat) = self.account.chat(peer.id) {
                chat.unread = (chat.unread - read).max(0);
            }
        }
        if read > 0 {
            self.send(Cmd::Read(peer, place.1, last));
        }
    }

    fn topics_ui(&mut self, ui: &mut egui::Ui, open: &Open) {
        let account = &self.account;
        let mut clicked = None;
        CentralPanel::default().show(ui, |ui| {
            let Some(topics) = account.topics.get(&open.peer.id) else {
                ui.centered_and_justified(|ui| ui.weak("Loading…"));
                return;
            };
            let list = ScrollArea::vertical().auto_shrink(false);
            list.show_rows(ui, ROW, topics.len(), |ui, range| {
                for topic in &topics[range] {
                    let thread = account.threads.get(&(open.peer.id, topic.id));
                    let draft = thread.map_or("", |t| &t.draft).trim();
                    let row = Row {
                        name: &topic.name,
                        last: if draft.is_empty() { &topic.last } else { draft },
                        draft: !draft.is_empty(),
                        date: topic.date,
                        unread: topic.unread,
                        quiet: false,
                        open: false,
                        picture: None,
                    };
                    if row_ui(ui, &row).clicked() {
                        clicked = Some(topic.id);
                    }
                }
            });
        });
        if clicked.is_some() {
            self.open_chat(open.peer, open.name.clone(), clicked);
        }
    }

    fn info_ui(&mut self, ui: &mut egui::Ui) {
        let account = &self.account;
        let Some((peer, name, info)) = &account.info else {
            return;
        };
        let now = jiff::Timestamp::now().as_second();
        let (mut cmd, mut clicked, mut wanted) = (None, None, Vec::new());
        let window = egui::Modal::new(Id::unique("info")).show(ui.ctx(), |ui| {
            ui.set_width(320.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        ui.close();
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let title = RichText::new(name).size(16.0).strong();
                        ui.add(Label::new(title).truncate());
                    });
                });
            });
            if let Some(chat) = account.chats.iter().find(|c| c.peer.id == peer.id) {
                let muted = account.is_muted(chat, now);
                ui.horizontal(|ui| cmd = chat_menu(ui, chat, muted));
            }
            ui.separator();
            let Some(info) = info else {
                ui.weak("Loading…");
                return;
            };
            if !info.about.is_empty() {
                let about = ScrollArea::vertical().id_salt("about").max_height(120.0);
                let about = about.min_scrolled_height(120.0);
                about.show(ui, |ui| ui.add(Label::new(&info.about).wrap()));
            }
            for fact in &info.facts {
                ui.weak(fact);
            }
            if info.members.is_empty() {
                return;
            }
            // Without the second one a new window starts out much too small for the list.
            let list = ScrollArea::vertical()
                .max_height(260.0)
                .min_scrolled_height(260.0);
            list.show_rows(ui, ROW, info.members.len(), |ui, range| {
                for member in &info.members[range] {
                    let known = account.avatars.get(&member.peer.id);
                    if let (None, Some(photo)) = (known, member.avatar) {
                        wanted.push((member.peer, photo));
                    }
                    let row = Row {
                        name: &member.name,
                        last: &member.last.1,
                        draft: false,
                        date: 0,
                        unread: 0,
                        quiet: false,
                        open: false,
                        picture: Some(known.and_then(Option::as_ref)),
                    };
                    if row_ui(ui, &row).clicked() {
                        clicked = Some((member.peer, member.name.clone()));
                    }
                }
            });
        });
        self.load_avatars(wanted);
        if let Some(cmd) = cmd {
            self.send(cmd);
        }
        if window.should_close() || clicked.is_some() {
            self.account.info = None;
        }
        if let Some((peer, name)) = clicked {
            self.open_chat(peer, name, None);
        }
    }

    fn forward_ui(&mut self, ui: &mut egui::Ui) {
        let account = &mut self.account;
        let Some((from, id, filter)) = &mut account.forward else {
            return;
        };
        let mut to = None;
        let window = egui::Modal::new(Id::unique("forward")).show(ui.ctx(), |ui| {
            ui.set_width(300.0);
            ui.label("Forward to");
            let edit = TextEdit::singleline(filter)
                .hint_text("Find a chat")
                .margin(Margin::symmetric(10, 6))
                .background_color(RAIL)
                .desired_width(f32::INFINITY);
            let edit = ui.add(edit);
            if ui.memory(|m| m.focused().is_none()) {
                edit.request_focus();
            }
            ui.add_space(6.0);
            let filter = filter.trim().to_lowercase();
            let mut rows: Vec<&Chat> = account.chats.iter().collect();
            rows.retain(|c| c.name.to_lowercase().contains(&filter));
            let list = ScrollArea::vertical().max_height(300.0).auto_shrink(false);
            list.show_rows(ui, 30.0, rows.len(), |ui, range| {
                for chat in &rows[range] {
                    let size = egui::vec2(ui.available_width(), 30.0);
                    let row = Button::selectable(false, &chat.name).truncate();
                    if ui.add(row.min_size(size)).clicked() {
                        to = Some((chat.peer, chat.name.clone()));
                    }
                }
            });
            ui.add_space(6.0);
            if ui.button("Cancel").clicked() {
                ui.close();
            }
        });
        let (from, id) = (*from, *id);
        if window.should_close() || to.is_some() {
            account.forward = None;
        }
        if let Some((to, name)) = to {
            self.send(Cmd::Forward { from, id, to, name });
        }
    }

    fn viewer_ui(&mut self, ui: &mut egui::Ui) {
        let account = &mut self.account;
        let Some((id, picture)) = &account.viewer else {
            return;
        };
        let small = account.photos.get(id).and_then(Option::as_ref);
        let room = ui.ctx().content_rect().size() * 0.94;
        let window = egui::Modal::new(Id::unique("viewer")).frame(Frame::NONE);
        let window = window.show(ui.ctx(), |ui| {
            // The small one stands in until the big one is there.
            let Some(texture) = picture.as_ref().or(small) else {
                ui.label("Loading…");
                return;
            };
            let image = egui::Image::new(texture).fit_to_exact_size(room);
            let image = ui.add(image.maintain_aspect_ratio(true).sense(Sense::click()));
            if image.on_hover_cursor(CursorIcon::ZoomOut).clicked() {
                ui.close();
            }
        });
        if window.should_close() {
            account.viewer = None;
        }
    }

    fn header_ui(&mut self, ui: &mut egui::Ui, open: &Open, actions: &mut Vec<Action>) {
        let search = Id::unique("search");
        let account = &mut self.account;
        let peer = open.peer;
        let topic = open.topic.and_then(|t| account.topic(peer.id, t));
        let name = topic.map_or(open.name.clone(), |t| format!("{}: {}", open.name, t.name));
        let is_topic = open.topic.is_some_and(|t| t != 0);
        let (mut info, mut back) = (false, false);
        let mut start = ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F));
        if account.searching && ui.input(|i| i.key_pressed(Key::Escape)) {
            account.stop_searching();
        }
        let frame = Frame::new().inner_margin(Margin::symmetric(16, 8));
        let panel = Panel::top("header").show_separator_line(false);
        panel.frame(frame).show(ui, |ui| {
            let title = Button::new(RichText::new(name).size(16.0).strong()).truncate();
            let title = title.frame_when_inactive(false);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let right = ui.max_rect().right();
                    if !account.searching {
                        if is_topic {
                            let left = Rect::from_min_size(ui.max_rect().min, Vec2::splat(30.0));
                            let left = egui::UiBuilder::new().max_rect(left);
                            let icon =
                                |ui: &mut egui::Ui| icon_button(ui, Icon::Back, "All topics");
                            back = ui.scope_builder(left, icon).inner.clicked();
                        }
                        start |=
                            icon_button(ui, Icon::Search, "Search in this chat (Ctrl+F)").clicked();
                        // As much room on the left keeps the name in the middle.
                        let mut rest = ui.available_rect_before_wrap();
                        rest.min.x += right - rest.max.x;
                        info = ui
                            .put(rest, title)
                            .on_hover_text("About this chat")
                            .clicked();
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
                    if edit.lost_focus()
                        && enter
                        && !account.query.trim().is_empty()
                        && let Some(topic) = open.topic
                    {
                        let query = account.query.trim().to_string();
                        actions.push(Action::Do(Cmd::SearchChat(peer, topic, query)));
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
        if info {
            account.info = Some((peer, open.name.clone(), None));
            self.send(Cmd::Info(peer));
        }
        if back {
            self.open_chat(peer, open.name.clone(), None);
        }
    }

    fn composer_ui(
        &mut self,
        ui: &mut egui::Ui,
        peer: PeerRef,
        place: Place,
        actions: &mut Vec<Action>,
    ) {
        let mut sent = false;
        let events = self.ui.clone();
        let account = &mut self.account;
        let thread = account.threads.entry(place).or_default();
        let dropped: Vec<_> = ui.input(|i| {
            let files = i.raw.dropped_files.iter();
            files.map(|f| f.path().to_path_buf()).collect()
        });
        if !dropped.is_empty() && thread.compose.edit.is_none() {
            let files = dropped.into_iter().filter(|p| p.is_file());
            thread.compose.files.extend(files.map(Attachment::File));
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
            thread.compose.files.retain(|file| {
                let name = match file {
                    Attachment::File(path) => path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into(),
                    Attachment::Picture(image) => {
                        let [width, height] = image.resolution();
                        format!("Picture, {width} × {height}")
                    }
                };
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
                    platform::pick_files(move |files| events.send(Event::Picked(place, files)));
                }
                let edit = TextEdit::multiline(&mut thread.compose.text)
                    .id_salt(place)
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
            let mut changed = edit.changed();
            if edit.has_focus() {
                for (key, mark) in [(Key::B, "**"), (Key::I, "__")] {
                    if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, key))
                        && let Some(mut state) = TextEditState::load(ui.ctx(), edit.id)
                        && let Some(range) = state.cursor.char_range()
                    {
                        let range = range.as_sorted_char_range();
                        let range = range.start.0..range.end.0;
                        let new = markup::toggle(&mut thread.compose.text, range, mark);
                        let range =
                            CCursorRange::two(CCursor::new(new.start), CCursor::new(new.end));
                        state.cursor.set_char_range(Some(range));
                        state.store(ui.ctx(), edit.id);
                        changed = true;
                    }
                }
                let pasted = |e: &egui::Event| match e {
                    egui::Event::PasteImage(image) => Some(Attachment::Picture(image.clone())),
                    _ => None,
                };
                if !editing {
                    let files = &mut thread.compose.files;
                    ui.input(|i| files.extend(i.events.iter().filter_map(pasted)));
                }
            }
            if changed && !editing {
                thread.typed = Some((Instant::now(), peer));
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
                } else {
                    // Sending also deletes the draft.
                    thread.draft.clear();
                    thread.typed = None;
                }
                sent = true;
                actions.push(Action::Do(Cmd::Send(peer, place.1, message)));
            }
        };
        panel
            .frame(frame)
            .show(ui, |ui| column(ui, |ui| field.show(ui, content)));
        if sent {
            self.account.stop_searching();
        }
    }
}

enum Icon {
    Back,
    Search,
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
        Icon::Back => line(&[[3.0, -6.0], [-3.0, 0.0], [3.0, 6.0]]),
        Icon::Search => {
            painter.circle_stroke(rect.center() - Vec2::splat(1.5), 5.5, stroke);
            line(&[[2.5, 2.5], [7.0, 7.0]]);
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

const ROW: f32 = 54.0;

/// A line in the list of chats, topics or members.
struct Row<'a> {
    name: &'a str,
    /// The last message, or a draft.
    last: &'a str,
    draft: bool,
    /// Unix time, 0 for none.
    date: i64,
    unread: i32,
    quiet: bool,
    open: bool,
    /// `Some(None)` if it is missing or still loading.
    picture: Option<Option<&'a TextureHandle>>,
}

fn row_ui(ui: &mut egui::Ui, row: &Row) -> Response {
    let size = egui::vec2(ui.available_width(), ROW);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| {
        let label = match row.unread {
            0 => row.name.to_string(),
            n => format!("{}, {n} unread", row.name),
        };
        egui::WidgetInfo::selected(egui::accesskit::Role::Button, true, row.open, label)
    });
    let painter = ui.painter();
    if row.open || response.hovered() {
        painter.rect_filled(rect, 8, if row.open { BUTTON } else { FIELD });
    }
    if response.has_focus() {
        let stroke = Stroke::new(1.0, ACCENT);
        painter.rect_stroke(rect, 8, stroke, egui::StrokeKind::Inside);
    }
    let mut left = rect.left() + 8.0;
    if let Some(picture) = row.picture {
        let circle = egui::vec2(38.0, 38.0);
        let center = egui::pos2(left + circle.x / 2.0, rect.center().y);
        let area = Rect::from_center_size(center, circle);
        match picture {
            Some(texture) => egui::Image::new(texture)
                .corner_radius(19)
                .paint_at(ui, area),
            None => {
                painter.circle_filled(center, circle.x / 2.0, BUTTON);
                let first = row.name.chars().find(|c| c.is_alphanumeric());
                let first = first.map_or(String::new(), |c| c.to_uppercase().collect());
                let font = FontId::proportional(16.0);
                painter.text(center, Align2::CENTER_CENTER, first, font, WEAK);
            }
        }
        left = area.right() + 10.0;
    }
    let right = rect.right() - 8.0;
    let line = |text: &str, size: f32, color: Color32, width: f32| {
        let font = FontId::proportional(size);
        let mut job = LayoutJob::simple_singleline(text.into(), font, color);
        job.wrap = TextWrapping::truncate_at_width(width.max(0.0));
        painter.layout_job(job)
    };
    let end = |text: String, color: Color32, y: f32| {
        let galley = line(&text, 11.0, color, f32::INFINITY);
        let x = right - galley.size().x;
        painter.galley(egui::pos2(x, y - galley.size().y / 2.0), galley, color);
        x - 6.0
    };
    // One line if there is nothing to say below the name.
    let (top, bottom) = match row.last.is_empty() && row.unread == 0 {
        true => (rect.center().y, rect.center().y),
        false => (rect.top() + 18.0, rect.top() + 37.0),
    };
    let date = if row.date == 0 {
        String::new()
    } else {
        when(row.date)
    };
    let name_end = end(date, WEAK, top);
    let unread = if row.unread == 0 {
        String::new()
    } else {
        row.unread.to_string()
    };
    let last_end = end(unread, if row.quiet { WEAK } else { ACCENT }, bottom);
    let name = line(row.name, 14.0, TEXT, name_end - left);
    painter.galley(egui::pos2(left, top - name.size().y / 2.0), name, TEXT);
    let (last, color) = match row.draft {
        true => (format!("Draft: {}", row.last.replace('\n', " ")), ACCENT),
        false => (row.last.to_string(), WEAK),
    };
    let last = line(&last, 12.0, color, last_end - left);
    painter.galley(egui::pos2(left, bottom - last.size().y / 2.0), last, color);
    response
}

/// The time today, the weekday in the last days, the date before that.
fn when(seconds: i64) -> String {
    let zone = jiff::tz::TimeZone::system();
    let Ok(date) = jiff::Timestamp::from_second(seconds) else {
        return String::new();
    };
    let (date, now) = (
        date.to_zoned(zone.clone()),
        jiff::Timestamp::now().to_zoned(zone),
    );
    let days = (now.date() - date.date()).get_days();
    let format = match days {
        0 => "%H:%M",
        1..=6 => "%a",
        _ if now.year() == date.year() => "%d %b",
        _ => "%d.%m.%y",
    };
    date.strftime(format).to_string()
}

/// What can be done with a chat, returns what was chosen.
fn chat_menu(ui: &mut egui::Ui, chat: &Chat, muted: bool) -> Option<Cmd> {
    let mut chosen = None;
    let mut button = |label: &str, cmd: Cmd| {
        if ui.button(label).clicked() {
            chosen = Some(cmd);
        }
    };
    button(
        if muted { "Unmute" } else { "Mute" },
        Cmd::Mute(chat.peer, !muted),
    );
    button(
        if chat.pinned { "Unpin" } else { "Pin" },
        Cmd::Pin(chat.peer, !chat.pinned),
    );
    button(
        if chat.archived {
            "Unarchive"
        } else {
            "Archive"
        },
        Cmd::Archive(chat.peer, !chat.archived),
    );
    chosen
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

/// How a message looks right now, apart from its content.
struct Look {
    /// `None` if the time stands below a later message.
    read: Option<bool>,
    photo: Option<Option<TextureHandle>>,
    /// Since when and how long it plays, `Some(None)` while loading.
    voice: Option<Option<(Instant, f32)>>,
    /// The user jumped to it.
    found: bool,
    jump: bool,
    /// Offer to show it among its neighbours.
    link: bool,
}

/// Returns whether the photo should start loading.
fn message_ui(
    ui: &mut egui::Ui,
    peer: PeerRef,
    msg: &Msg,
    look: &Look,
    actions: &mut Vec<Action>,
) -> bool {
    let (align, color) = match msg.out {
        true => (Align::Max, Color32::WHITE),
        false => (Align::Min, TEXT),
    };
    let sticker = msg.kind == Kind::Sticker && msg.photo.is_some();
    let frame = match msg.out && !sticker {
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
                if let Some(forwarded) = &msg.forwarded {
                    let forwarded = RichText::new(forwarded).italics().color(WEAK);
                    ui.add(Label::new(forwarded).truncate());
                }
                if let Some((id, quote)) = &msg.quote {
                    let quote = RichText::new(format!("» {quote}")).italics().color(color);
                    let quote = Label::new(quote).truncate().sense(Sense::click());
                    let quote = ui.add(quote).on_hover_cursor(CursorIcon::PointingHand);
                    if quote.clicked() {
                        actions.push(Action::Jump(*id));
                    }
                }
                if let Some((picture, [w, h])) = &msg.photo {
                    let longest = if sticker { 160.0 } else { 320.0 };
                    let scale = (longest / w).min(longest / h).min(1.0);
                    let area = egui::vec2(w * scale, h * scale);
                    let sense = match msg.large {
                        Some(_) => Sense::click(),
                        None => Sense::hover(),
                    };
                    let (rect, response) = ui.allocate_exact_size(area, sense);
                    response.widget_info(|| {
                        let role = egui::accesskit::Role::Image;
                        egui::WidgetInfo::labeled(role, true, &msg.tag)
                    });
                    if let Some(Some(texture)) = &look.photo {
                        egui::Image::new(texture)
                            .corner_radius(4)
                            .paint_at(ui, rect);
                    } else {
                        if !sticker {
                            ui.painter().rect_filled(rect, 4, FIELD);
                        }
                        if look.photo.is_none() && ui.is_rect_visible(rect) {
                            load_photo = true;
                            let cmd = Cmd::Photo(peer, msg.id, picture.clone());
                            actions.push(Action::Do(cmd));
                        }
                    }
                    if let Some(large) = &msg.large
                        && response.on_hover_cursor(CursorIcon::ZoomIn).clicked()
                    {
                        actions.push(Action::View(msg.id, large.clone()));
                    }
                }
                match (msg.kind, &msg.file) {
                    (Kind::Voice(seconds), Some((media, _))) if cfg!(windows) => {
                        let time = |s: i32| format!("{}:{:02}", s / 60, s % 60);
                        let label = match look.voice {
                            None => format!("Play voice message ({})", time(seconds)),
                            Some(None) => "Loading…".into(),
                            Some(Some((since, _))) => {
                                let now = since.elapsed().as_secs() as i32;
                                format!("Stop ({} of {})", time(now), time(seconds))
                            }
                        };
                        if ui.button(label).clicked() {
                            actions.push(Action::Play(msg.id, media.clone()));
                        }
                    }
                    (Kind::File | Kind::Voice(_), Some((media, name))) => {
                        if ui.button(format!("Save {}", msg.tag)).clicked() {
                            actions.push(Action::Save(name.clone()));
                            let cmd = Cmd::Save(peer, msg.id, media.clone(), name.clone());
                            actions.push(Action::Do(cmd));
                        }
                    }
                    _ => {
                        if let Some(poll) = &msg.poll {
                            poll_ui(ui, peer, msg.id, poll, actions);
                        } else if msg.photo.is_none() && !msg.tag.is_empty() {
                            ui.colored_label(color, &msg.tag);
                        }
                    }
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
            if look.jump {
                let animation = egui::style::ScrollAnimation::none();
                ui.scroll_to_rect_animation(rect, Some(Align::Center), animation);
                // It takes effect in the next frame.
                ui.ctx().request_repaint();
            }
            if look.found {
                let stroke = Stroke::new(1.5, ACCENT);
                let area = rect.expand(4.0);
                let outside = egui::StrokeKind::Outside;
                ui.painter().rect_stroke(area, 12, stroke, outside);
            }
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
            if look.link && ui.small_button("Show in chat").clicked() {
                actions.push(Action::Jump(msg.id));
            }
            if let Some(read) = look.read {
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

fn poll_ui(ui: &mut egui::Ui, peer: PeerRef, id: i32, poll: &Poll, actions: &mut Vec<Action>) {
    ui.add(Label::new(RichText::new(&poll.question).strong()).wrap());
    let kind = if poll.quiz { "Quiz" } else { "Poll" };
    let who = match poll.public {
        true => "others see your vote",
        false => "anonymous",
    };
    let state = if poll.closed { "closed" } else { who };
    ui.weak(format!("{kind}, {state}, {} voted", poll.total));

    let ballot_id = ui.scope_id().with("ballot");
    let mut ballot: Vec<Vec<u8>> = ui.data(|d| d.get_temp(ballot_id)).unwrap_or_default();
    for answer in &poll.answers {
        if poll.voted() || poll.closed {
            let share = answer.voters as f32 / poll.total.max(1) as f32;
            let mine = if answer.mine { ", your vote" } else { "" };
            let correct = if answer.correct { ", correct" } else { "" };
            let label = format!("{} ({:.0}%{mine}{correct})", answer.text, share * 100.0);
            ui.add(Label::new(label).wrap());
            let width = ui.available_width().min(240.0);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 4.0), Sense::hover());
            let mut filled = rect;
            filled.set_width(rect.width() * share.min(1.0));
            ui.painter().rect_filled(rect, 2, BUTTON);
            ui.painter().rect_filled(filled, 2, ACCENT);
        } else if poll.multiple {
            let mut on = ballot.contains(&answer.option);
            if ui.checkbox(&mut on, &answer.text).changed() {
                ballot.retain(|option| *option != answer.option);
                if on {
                    ballot.push(answer.option.clone());
                }
            }
        } else if ui.add(Button::new(&answer.text).wrap()).clicked() {
            let vote = vec![answer.option.clone()];
            actions.push(Action::Do(Cmd::Vote(peer, id, vote)));
        }
    }
    if poll.voted() {
        ballot.clear();
        if poll.can_undo && !poll.closed && ui.small_button("Take back my vote").clicked() {
            actions.push(Action::Do(Cmd::Vote(peer, id, vec![])));
        }
    } else if !ballot.is_empty() && !poll.closed && ui.button("Vote").clicked() {
        actions.push(Action::Do(Cmd::Vote(peer, id, ballot.clone())));
    }
    ui.data_mut(|d| d.insert_temp(ballot_id, ballot));
}

fn menu_ui(ui: &mut egui::Ui, peer: PeerRef, msg: &Msg, actions: &mut Vec<Action>) {
    if ui.button("Reply").clicked() {
        actions.push(Action::Reply(msg.id, msg.snippet()));
    }
    if ui.button("Forward").clicked() {
        actions.push(Action::Forward(msg.id));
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
        let cmd = Cmd::Save(peer, msg.id, media.clone(), name.clone());
        actions.push(Action::Do(cmd));
    }
    if msg.out {
        if !msg.text.is_empty() {
            let edit = ui.add_enabled(msg.source.is_some(), Button::new("Edit"));
            if let Some(source) = &msg.source
                && edit.clicked()
            {
                actions.push(Action::Edit(msg.id, source.clone()));
            }
            edit.on_disabled_hover_text("Editing here would change its formatting");
        }
        if ui.button("Delete").clicked() {
            actions.push(Action::Delete(msg.id));
        }
    }
}

/// Selectable text whose links can be clicked and show where they really lead.
fn text_ui(ui: &mut egui::Ui, msg: &Msg, color: Color32, actions: &mut Vec<Action>) {
    let plain = TextFormat::simple(TextStyle::Body.resolve(ui.style()), color);
    // Every place where the look can change.
    let ranges = msg.links.iter().map(|(range, _)| range);
    let ranges = ranges.chain(msg.styles.iter().map(|(range, _)| range));
    let mut cuts: Vec<usize> = ranges.flat_map(|r| [r.start, r.end]).collect();
    cuts.extend([0, msg.text.len()]);
    cuts.sort_unstable();
    cuts.dedup();
    let mut job = LayoutJob::default();
    for cut in cuts.windows(2) {
        let covers = |range: &std::ops::Range<usize>| range.start <= cut[0] && cut[1] <= range.end;
        let mut format = plain.clone();
        if msg.links.iter().any(|(range, _)| covers(range)) {
            format.underline = Stroke::new(1.0, color);
        }
        for (_, style) in msg.styles.iter().filter(|(range, _)| covers(range)) {
            match style {
                Style::Bold => {
                    format.font_id.family = bold();
                    format.color = Color32::WHITE;
                }
                Style::Italic => format.italics = true,
                Style::Strike => format.strikethrough = Stroke::new(1.0, color),
                Style::Underline => format.underline = Stroke::new(1.0, color),
                Style::Code => {
                    format.font_id = TextStyle::Monospace.resolve(ui.style());
                    format.background = RAIL;
                }
            }
        }
        job.append(&msg.text[cut[0]..cut[1]], 0.0, format);
    }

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
