#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod backend;
mod platform;
#[cfg(test)]
mod tests;
mod ui;
mod vault;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};

use backend::{Chat, Cmd, Event, Msg, Outgoing, PAGE, Scope, Step, Ui};
use eframe::egui::{self, Color32, TextureHandle, TextureOptions, ViewportCommand};
use grammers_session::types::{PeerId, PeerRef};
use tokio::sync::mpsc::UnboundedSender;

enum Screen {
    Connecting,
    Ask(Step),
    Chats,
}

#[derive(Default)]
struct Thread {
    msgs: Vec<Msg>,
    complete: bool,
    loading: bool,
    sending: usize,
    compose: Outgoing,
    /// What was being typed when an edit began.
    stash: Option<Outgoing>,
    /// Content height before older messages were added, to keep the reading position.
    height_before: Option<f32>,
    height: f32,
}

/// Everything that belongs to the login, dropped as a whole on logout.
#[derive(Default)]
struct Account {
    chats: Vec<Chat>,
    chats_loaded: bool,
    default_mute: HashMap<Scope, i32>,
    threads: HashMap<PeerId, Thread>,
    open: Option<(PeerRef, String)>,
    filter: String,
    people: Vec<Chat>,
    searching: bool,
    query: String,
    results: Option<Vec<Msg>>,
    /// Of the open chat only; `None` while loading.
    // shortcut: keeps every photo scrolled past until the chat is closed, evict if photo-heavy chats eat memory
    photos: HashMap<i32, Option<TextureHandle>>,
    toasts: Vec<(PeerRef, String, String)>,
    focus_composer: bool,
}

struct App {
    ui: Ui,
    cmd: UnboundedSender<Cmd>,
    events: Receiver<Event>,
    screen: Screen,
    input: [String; 2],
    error: String,
    notice: Option<(String, Option<PathBuf>)>,
    /// Question, button and what the button does.
    confirm: Option<(&'static str, &'static str, Cmd)>,
    /// In the tray; egui keeps reporting the last focus state then.
    hidden: bool,
    account: Account,
    #[cfg(windows)]
    tray: Option<tray_icon::TrayIcon>,
}

/// Replaces the id range `page` covers. `latest` also drops everything older, which would leave a gap.
fn merge(msgs: &mut Vec<Msg>, page: Vec<Msg>, latest: bool) {
    let lo = page.iter().map(|m| m.id).min().unwrap_or(0);
    let hi = page.iter().map(|m| m.id).max().unwrap_or(0);
    msgs.retain(|m| m.id > hi || (m.id < lo && !latest));
    msgs.extend(page);
    msgs.sort_by_key(|m| m.id);
}

impl Thread {
    fn end_edit(&mut self) {
        self.compose = self.stash.take().unwrap_or_default();
    }

    /// Puts back what could not be sent without losing what was typed since.
    fn restore(&mut self, mut failed: Outgoing) {
        if failed.edit.is_some() && self.compose.edit.is_none() {
            self.stash = Some(std::mem::replace(&mut self.compose, failed));
            return;
        }
        let slot = match self.compose.edit {
            Some(_) => self.stash.get_or_insert_default(),
            None => &mut self.compose,
        };
        if !failed.text.is_empty() && !slot.text.is_empty() {
            failed.text.push('\n');
        }
        failed.text += &slot.text;
        failed.files.append(&mut slot.files);
        failed.reply_to = failed.reply_to.or(slot.reply_to.take());
        failed.edit = None;
        *slot = failed;
    }
}

impl Account {
    /// All places that show messages of this chat.
    fn lists(&mut self, peer: PeerId) -> impl Iterator<Item = &mut Vec<Msg>> {
        let open = self.open.as_ref().is_some_and(|(p, _)| p.id == peer);
        let thread = self.threads.get_mut(&peer).map(|t| &mut t.msgs);
        thread
            .into_iter()
            .chain(self.results.as_mut().filter(|_| open))
    }

    fn message(&mut self, peer: PeerId, id: i32) -> impl Iterator<Item = &mut Msg> {
        self.lists(peer).flatten().filter(move |m| m.id == id)
    }

    fn chat(&mut self, peer: PeerId) -> Option<&mut Chat> {
        self.chats.iter_mut().find(|c| c.peer.id == peer)
    }

    fn stop_finding(&mut self) {
        self.filter.clear();
        self.people.clear();
    }

    fn stop_searching(&mut self) {
        self.searching = false;
        self.query.clear();
        self.results = None;
    }

    fn sort_chats(&mut self) {
        self.chats
            .sort_by_key(|c| std::cmp::Reverse((c.pinned, c.date)));
    }

    fn muted(&self, peer: PeerId, scope: Scope, now: i64) -> bool {
        let own = self.chats.iter().find(|c| c.peer.id == peer);
        let until = own
            .and_then(|c| c.mute_until)
            .or(self.default_mute.get(&scope).copied());
        until.is_some_and(|until| i64::from(until) > now)
    }
}

impl App {
    fn new(ui: Ui, cmd: UnboundedSender<Cmd>, events: Receiver<Event>) -> Self {
        ui::style(&ui.1);
        App {
            ui,
            cmd,
            events,
            screen: Screen::Connecting,
            input: Default::default(),
            error: String::new(),
            notice: None,
            confirm: None,
            hidden: false,
            account: Account::default(),
            #[cfg(windows)]
            tray: None,
        }
    }

    fn send(&self, cmd: Cmd) {
        let _ = self.cmd.send(cmd);
    }

    fn open_chat(&mut self, peer: PeerRef, name: String) {
        let account = &mut self.account;
        account.open = Some((peer, name));
        account.photos.clear();
        account.stop_finding();
        account.stop_searching();
        account.focus_composer = true;
        account.threads.entry(peer.id).or_default().loading = true;
        self.send(Cmd::Load { peer, before: 0 });
    }

    fn apply(&mut self, event: Event, focused: bool) {
        let account = &mut self.account;
        match event {
            Event::Ask(step) => self.screen = Screen::Ask(step),
            Event::Ready => self.screen = Screen::Chats,
            Event::LoggedOut => {
                self.account = Account::default();
                self.screen = Screen::Connecting;
            }
            Event::Error(e) => self.error = e,
            Event::Saved(Ok(path)) => {
                self.notice = Some((format!("Saved {}", path.display()), Some(path)));
            }
            Event::Saved(Err(e)) => {
                self.notice = None;
                self.error = e;
            }
            Event::Chats(page, last) => {
                for chat in page {
                    account.chats.retain(|c| c.peer.id != chat.peer.id);
                    account.chats.push(chat);
                }
                account.sort_chats();
                account.chats_loaded |= last;
            }
            Event::Open(peer, name) => self.open_chat(peer, name),
            Event::Unread(id, count) => {
                if let Some(chat) = account.chat(id) {
                    chat.unread = count;
                }
            }
            Event::ReadByThem(id, max_id) => {
                if let Some(chat) = account.chat(id) {
                    chat.read_by_them = chat.read_by_them.max(max_id);
                }
            }
            Event::Mute(id, until) => {
                if let Some(chat) = account.chat(id) {
                    chat.mute_until = until;
                }
            }
            Event::DefaultMute(scope, until) => {
                account.default_mute.insert(scope, until);
            }
            Event::History { peer, before, page } => {
                let thread = account.threads.entry(peer).or_default();
                thread.loading = false;
                thread.complete = page.len() < PAGE;
                if before != 0 {
                    thread.height_before = Some(thread.height);
                }
                merge(&mut thread.msgs, page, before == 0);
            }
            Event::HistoryFailed(peer, e) => {
                account.threads.entry(peer).or_default().loading = false;
                self.error = e;
            }
            Event::New(chat, msg) => {
                let now = jiff::Timestamp::now().as_second();
                // Until the chat list is there we can't know what is muted.
                if chat.unread > 0
                    && !focused
                    && !msg.silent
                    && account.chats_loaded
                    && !account.muted(chat.peer.id, chat.scope, now)
                {
                    let text = match &msg.sender {
                        Some(sender) => format!("{sender}: {}", msg.snippet()),
                        None => msg.snippet(),
                    };
                    account.toasts.push((chat.peer, chat.name.clone(), text));
                }
                if let Some(thread) = account.threads.get_mut(&chat.peer.id) {
                    merge(&mut thread.msgs, vec![msg], false);
                }
                match account.chat(chat.peer.id) {
                    Some(known) => {
                        known.unread += chat.unread;
                        known.date = known.date.max(chat.date);
                    }
                    None => account.chats.push(chat),
                }
                account.sort_chats();
            }
            Event::Edited(peer, msg) => {
                for old in account.message(peer, msg.id) {
                    let quote = old.quote.take();
                    *old = Msg {
                        quote,
                        ..msg.clone()
                    };
                }
            }
            Event::Deleted(channel, ids) => {
                // Telegram only names the chat for channels; other ids are unique per account.
                let peers: Vec<PeerId> = match channel {
                    Some(channel) => vec![channel],
                    None => {
                        let all = account.threads.keys().copied();
                        all.filter(|p| !backend::is_channel(*p)).collect()
                    }
                };
                for peer in peers {
                    for list in account.lists(peer) {
                        list.retain(|m| !ids.contains(&m.id));
                    }
                }
            }
            Event::Reactions(peer, id, new, min) => {
                for msg in account.message(peer, id) {
                    let mut new = new.clone();
                    if min {
                        for r in &mut new {
                            r.mine = msg.reactions.iter().any(|o| o.mine && o.emoji == r.emoji);
                        }
                    }
                    msg.reactions = new;
                }
            }
            Event::Picked(peer, files) => {
                let picked = Outgoing {
                    files,
                    ..Default::default()
                };
                account.threads.entry(peer).or_default().restore(picked);
                account.focus_composer = true;
            }
            Event::Sent(peer) => {
                let thread = account.threads.entry(peer).or_default();
                thread.sending = thread.sending.saturating_sub(1);
            }
            Event::SendFailed(peer, message, e) => {
                let thread = account.threads.entry(peer).or_default();
                thread.sending = thread.sending.saturating_sub(1);
                thread.restore(message);
                self.error = format!("Not sent, it is back in the text box: {e}");
            }
            Event::Found(peer, msgs) => {
                if account.open.as_ref().is_some_and(|(p, _)| p.id == peer) {
                    account.results = Some(msgs);
                }
            }
            Event::People(people) => {
                if people.is_empty() {
                    self.notice = Some(("Nobody found with that name".into(), None));
                }
                account.people = people;
            }
            Event::Photo(peer, id, image) => {
                if let Some(image) = image
                    && account.open.as_ref().is_some_and(|(p, _)| p.id == peer)
                {
                    let ctx = &self.ui.1;
                    let texture = ctx.load_texture("photo", image, TextureOptions::LINEAR);
                    account.photos.insert(id, Some(texture));
                }
            }
        }
    }

    fn show_toasts(&mut self) {
        let mut toasts = std::mem::take(&mut self.account.toasts);
        // After a reconnect everything missed arrives at once.
        if toasts.len() > 3 {
            let count = toasts.len();
            let (peer, name, _) = toasts.swap_remove(count - 1);
            toasts = vec![(peer, name, format!("{count} new messages"))];
        }
        for (peer, name, text) in toasts {
            let (ui, chat) = (self.ui.clone(), name.clone());
            platform::notify(name, text, move || {
                ui.send(Event::Open(peer, chat.clone()));
                platform::show_window(&ui.1);
            });
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let focused = !self.hidden && ctx.input(|i| i.focused);
        while let Ok(event) = self.events.try_recv() {
            self.apply(event, focused);
        }
        self.show_toasts();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.hidden = false;
        #[cfg(windows)]
        if ui.input(|i| i.viewport().close_requested())
            && self.tray.is_some()
            && !platform::QUIT.load(std::sync::atomic::Ordering::Relaxed)
        {
            self.hidden = true;
            ui.ctx().send_viewport_cmd(ViewportCommand::CancelClose);
            ui.ctx().send_viewport_cmd(ViewportCommand::Visible(false));
        }
        self.window_ui(ui);
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        Color32::to_normalized_gamma_f32(visuals.panel_fill)
    }
}

/// A light feather on a violet disc, as RGBA pixels and their side length.
fn icon() -> (Vec<u8>, u32) {
    const SIZE: u32 = 32;
    let disc = |x: f32, y: f32| x.hypot(y) < 0.98;
    let feather = |x: f32, y: f32| {
        // Along the feather, which points to the top right, and across it.
        let (along, across) = ((x - y) * 0.707, (x + y) * 0.707);
        let bow = 1.0 - ((along - 0.15) / 0.62).powi(2);
        let vane = bow > 0.0 && across.abs() < 0.32 * bow.sqrt();
        let shaft = across.abs() < 0.045 && (-0.8..0.45).contains(&along);
        let notch = across > 0.0 && (-0.02..0.07).contains(&(along - across));
        if vane { !shaft && !notch } else { shaft }
    };
    let pixel = |i: u32| {
        // How much of the pixel a shape covers, for smooth edges.
        let cover = |shape: &dyn Fn(f32, f32) -> bool| {
            let at = |pixel, sub| ((pixel * 4 + sub) as f32 + 0.5) / (SIZE * 2) as f32 - 1.0;
            let inside = |s: &u32| shape(at(i % SIZE, s % 4), at(i / SIZE, s / 4));
            (0..16).filter(inside).count() as f32 / 16.0
        };
        let light = cover(&feather);
        let mix = |dark: f32, bright: f32| (dark + (bright - dark) * light) as u8;
        let alpha = (cover(&disc) * 255.0) as u8;
        [mix(83.0, 255.0), mix(74.0, 255.0), mix(183.0, 255.0), alpha]
    };
    ((0..SIZE * SIZE).flat_map(pixel).collect(), SIZE)
}

fn main() -> eframe::Result {
    #[cfg(windows)]
    platform::announce();
    let (rgba, size) = icon();
    let window_icon = egui::IconData {
        rgba,
        width: size,
        height: size,
    };
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default()
            .with_icon(window_icon)
            .with_min_inner_size([500.0, 360.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Feathergram",
        options,
        Box::new(|cc| {
            let (event_tx, events) = channel();
            let (cmd, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
            let ui = Ui(event_tx, cc.egui_ctx.clone());
            platform::register_notifications();
            backend::start(ui.clone(), cmd_rx);
            #[allow(unused_mut)]
            let mut app = App::new(ui, cmd, events);
            #[cfg(windows)]
            {
                app.tray = platform::tray(&cc.egui_ctx, icon());
            }
            Ok(Box::new(app))
        }),
    )
}
