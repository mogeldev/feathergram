#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod backend;
mod markup;
mod platform;
#[cfg(test)]
mod tests;
mod ui;
mod vault;
mod voice;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use backend::{
    Attachment, Chat, Cmd, Event, Folder, Info, Msg, Outgoing, PAGE, Place, Scope, Step, Topic, Ui,
};
use eframe::egui::{self, Color32, TextureHandle, TextureOptions, ViewportCommand};
use grammers_session::types::{PeerId, PeerRef};
use tokio::sync::mpsc::UnboundedSender;

/// A draft is saved after this long without typing.
const PAUSE: Duration = Duration::from_secs(1);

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
    /// The draft Telegram knows, shared with the user's other devices.
    draft: String,
    /// When the text last changed, until it is saved as a draft.
    typed: Option<(Instant, PeerRef)>,
}

#[derive(Clone)]
struct Open {
    peer: PeerRef,
    name: String,
    /// 0 if the chat has no topics, `None` while choosing one.
    topic: Option<i32>,
}

impl Open {
    fn place(&self) -> Option<Place> {
        self.topic.map(|topic| (self.peer.id, topic))
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Tab {
    #[default]
    All,
    Folder(usize),
    Archive,
}

/// Everything that belongs to the login, dropped as a whole on logout.
#[derive(Default)]
struct Account {
    chats: Vec<Chat>,
    chats_loaded: bool,
    default_mute: HashMap<Scope, i32>,
    threads: HashMap<Place, Thread>,
    topics: HashMap<PeerId, Vec<Topic>>,
    folders: Vec<Folder>,
    tab: Tab,
    // shortcut: kept until logout at 16 KB each, evict if somebody scrolls through thousands of chats
    avatars: HashMap<PeerId, Option<TextureHandle>>,
    open: Option<Open>,
    filter: String,
    people: Vec<Chat>,
    searching: bool,
    query: String,
    /// What a search found, or the messages around an old one.
    results: Option<Vec<Msg>>,
    /// The message to scroll to, and the one to highlight.
    jump: Option<i32>,
    found: Option<i32>,
    /// The picture in full size, `None` while loading.
    viewer: Option<(i32, Option<TextureHandle>)>,
    info: Option<(PeerRef, String, Option<Info>)>,
    /// The message to forward and what was typed to find the chat.
    forward: Option<(PeerRef, i32, String)>,
    /// The voice message being played, since when and how long. `None` while loading.
    voice: Option<(i32, Option<(Instant, f32)>)>,
    /// Of the open chat only; `None` while loading.
    // shortcut: keeps every photo scrolled past until the chat is closed, evict if photo-heavy chats eat memory
    photos: HashMap<i32, Option<TextureHandle>>,
    /// With the topic to open.
    toasts: Vec<(PeerRef, i32, String, String)>,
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
    /// Question, button and what the button does, `None` quits.
    confirm: Option<(&'static str, &'static str, Option<Cmd>)>,
    /// The user was told that messages are still on their way.
    quit_anyway: bool,
    /// In the tray; egui keeps reporting the last focus state then.
    hidden: bool,
    /// Go to the tray at once, for the start with Windows.
    start_hidden: bool,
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

    /// The text of a new message, also while an older one is being edited.
    fn unsent(&mut self) -> &mut String {
        match self.compose.edit {
            Some(_) => &mut self.stash.get_or_insert_default().text,
            None => &mut self.compose.text,
        }
    }

    /// A chat that isn't open only needs its newest page, opening it loads that anew.
    fn trim(&mut self) {
        let extra = self.msgs.len().saturating_sub(PAGE);
        if extra > 0 {
            self.msgs.drain(..extra);
            self.complete = false;
        }
    }

    /// Takes over what was typed on another device, unless something was typed here since.
    fn set_draft(&mut self, text: String) {
        let known = std::mem::replace(&mut self.draft, text.clone());
        if *self.unsent() == known {
            *self.unsent() = text;
        }
    }
}

impl Account {
    /// All places that show messages of this chat.
    fn lists(&mut self, peer: PeerId) -> impl Iterator<Item = &mut Vec<Msg>> {
        let open = self.open.as_ref().is_some_and(|o| o.peer.id == peer);
        let threads = self.threads.iter_mut().filter(move |(p, _)| p.0 == peer);
        threads
            .map(|(_, thread)| &mut thread.msgs)
            .chain(self.results.as_mut().filter(|_| open))
    }

    fn message(&mut self, peer: PeerId, id: i32) -> impl Iterator<Item = &mut Msg> {
        self.lists(peer).flatten().filter(move |m| m.id == id)
    }

    fn chat(&mut self, peer: PeerId) -> Option<&mut Chat> {
        self.chats.iter_mut().find(|c| c.peer.id == peer)
    }

    /// Something is still on its way out, leaving now would drop it.
    fn is_sending(&self) -> bool {
        self.threads.values().any(|t| t.sending > 0)
    }

    fn stop_finding(&mut self) {
        self.filter.clear();
        self.people.clear();
    }

    fn stop_searching(&mut self) {
        self.searching = false;
        self.query.clear();
        self.results = None;
        self.jump = None;
        self.found = None;
    }

    fn stop_voice(&mut self) {
        if self.voice.take().is_some() {
            platform::stop_sound();
        }
    }

    fn topic(&mut self, peer: PeerId, topic: i32) -> Option<&mut Topic> {
        self.topics
            .get_mut(&peer)?
            .iter_mut()
            .find(|t| t.id == topic)
    }

    fn is_muted(&self, chat: &Chat, now: i64) -> bool {
        let default = self.default_mute.get(&chat.scope).copied();
        let until = chat.mute_until.or(default);
        until.is_some_and(|until| i64::from(until) > now)
    }

    fn sort_chats(&mut self) {
        self.chats
            .sort_by_key(|c| std::cmp::Reverse((c.pinned, c.date)));
    }

    fn muted(&self, peer: PeerId, scope: Scope, now: i64) -> bool {
        match self.chats.iter().find(|c| c.peer.id == peer) {
            Some(chat) => self.is_muted(chat, now),
            None => {
                let default = self.default_mute.get(&scope);
                default.is_some_and(|&until| i64::from(until) > now)
            }
        }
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
            quit_anyway: false,
            hidden: false,
            start_hidden: false,
            account: Account::default(),
            #[cfg(windows)]
            tray: None,
        }
    }

    fn send(&self, cmd: Cmd) {
        let _ = self.cmd.send(cmd);
    }

    fn hides_on_close(&self) -> bool {
        #[cfg(windows)]
        return self.tray.is_some() && !platform::QUIT.load(std::sync::atomic::Ordering::Relaxed);
        #[cfg(not(windows))]
        false
    }

    fn ask_before_closing(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.viewport().close_requested())
            && self.account.is_sending()
            && !self.quit_anyway
            && !self.hides_on_close()
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            platform::show_window(ctx);
            self.confirm = Some(("Messages are still being sent. Quit anyway?", "Quit", None));
        }
    }

    /// In a forum without a topic, the user gets to choose one.
    fn open_chat(&mut self, peer: PeerRef, name: String, topic: Option<i32>) {
        let account = &mut self.account;
        let mut known = account.chats.iter().chain(&account.people);
        let forum = known.any(|c| c.peer.id == peer.id && c.forum);
        let topic = if forum { topic } else { Some(0) };
        if let Some(left) = account.open.as_ref().and_then(Open::place)
            && let Some(thread) = account.threads.get_mut(&left)
        {
            thread.trim();
        }
        account.open = Some(Open { peer, name, topic });
        account.stop_voice();
        account.photos.clear();
        account.stop_finding();
        account.stop_searching();
        account.focus_composer = true;
        if let Some(topic) = topic {
            let place = (peer.id, topic);
            account.threads.entry(place).or_default().loading = true;
            self.send(Cmd::Load {
                peer,
                topic,
                before: 0,
            });
        }
        if forum {
            self.send(Cmd::Topics(peer));
        }
    }

    fn apply(&mut self, event: Event, focused: bool) {
        let account = &mut self.account;
        match event {
            Event::Ask(step) => self.screen = Screen::Ask(step),
            Event::Ready => self.screen = Screen::Chats,
            Event::LoggedOut => {
                account.stop_voice();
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
                for mut chat in page {
                    let draft = std::mem::take(&mut chat.draft);
                    let place = (chat.peer.id, 0);
                    if !draft.is_empty() || account.threads.contains_key(&place) {
                        account.threads.entry(place).or_default().set_draft(draft);
                    }
                    account.chats.retain(|c| c.peer.id != chat.peer.id);
                    account.chats.push(chat);
                }
                account.sort_chats();
                account.chats_loaded |= last;
            }
            Event::Open(peer, name, topic) => {
                self.open_chat(peer, name, Some(topic).filter(|t| *t != 0));
            }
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
            Event::History {
                place,
                before,
                page,
            } => {
                let thread = account.threads.entry(place).or_default();
                thread.loading = false;
                // Pages of a topic can have gaps where messages were deleted.
                thread.complete = page.is_empty() || (place.1 == 0 && page.len() < PAGE);
                if before != 0 {
                    thread.height_before = Some(thread.height);
                }
                merge(&mut thread.msgs, page, before == 0);
            }
            Event::HistoryFailed(place, e) => {
                account.threads.entry(place).or_default().loading = false;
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
                    let (name, text) = (chat.name.clone(), msg.preview());
                    account.toasts.push((chat.peer, msg.topic, name, text));
                }
                let open = account.open.as_ref().map(|o| o.peer.id);
                match account.topic(chat.peer.id, msg.topic) {
                    Some(topic) => {
                        topic.unread += chat.unread;
                        topic.date = topic.date.max(chat.date);
                        topic.last = msg.preview();
                    }
                    None if msg.topic != 0 && open == Some(chat.peer.id) => {
                        let _ = self.cmd.send(Cmd::Topics(chat.peer));
                    }
                    None => {}
                }
                let place = (chat.peer.id, msg.topic);
                let shown = account.open.as_ref().and_then(Open::place) == Some(place);
                if let Some(thread) = account.threads.get_mut(&place) {
                    merge(&mut thread.msgs, vec![msg], false);
                    if !shown {
                        thread.trim();
                    }
                }
                match account.chat(chat.peer.id) {
                    Some(known) => {
                        known.unread += chat.unread;
                        if chat.date >= known.date {
                            known.date = chat.date;
                            known.last = chat.last;
                        }
                    }
                    None => {
                        // Our first message to somebody can come back without their name.
                        let name = match &account.open {
                            Some(open) if open.peer.id == chat.peer.id => open.name.clone(),
                            _ => chat.name.clone(),
                        };
                        account.chats.push(Chat { name, ..chat });
                    }
                }
                account.sort_chats();
            }
            Event::Edited(peer, msg) => {
                if let Some(chat) = account.chat(peer)
                    && chat.last.0 == msg.id
                {
                    chat.last.1 = msg.preview();
                }
                for old in account.message(peer, msg.id) {
                    let mut new = msg.clone();
                    new.keep_marks(old);
                    new.quote = old.quote.take();
                    *old = new;
                }
            }
            Event::Deleted(channel, ids) => {
                // Telegram only names the chat for channels; other ids are unique per account.
                let peers: Vec<PeerId> = match channel {
                    Some(channel) => vec![channel],
                    None => {
                        let all = account.chats.iter().map(|c| c.peer.id);
                        let all = all.chain(account.threads.keys().map(|p| p.0));
                        all.filter(|p| !backend::is_channel(*p)).collect()
                    }
                };
                for peer in peers {
                    for list in account.lists(peer) {
                        list.retain(|m| !ids.contains(&m.id));
                    }
                    let newest = account.lists(peer).filter_map(|l| l.last());
                    let newest = newest.max_by_key(|m| m.id).map(|m| (m.id, m.preview()));
                    if let Some(chat) = account.chat(peer)
                        && ids.contains(&chat.last.0)
                    {
                        chat.last = newest.unwrap_or((0, "Deleted message".into()));
                    }
                }
            }
            Event::Reactions(peer, id, new, min) => {
                for msg in account.message(peer, id) {
                    let mut new = new.clone();
                    if min {
                        backend::keep_mine(&mut new, &msg.reactions);
                    }
                    msg.reactions = new;
                }
            }
            Event::Picked(place, files) => {
                let picked = Outgoing {
                    files: files.into_iter().map(Attachment::File).collect(),
                    ..Default::default()
                };
                account.threads.entry(place).or_default().restore(picked);
                account.focus_composer = true;
            }
            Event::Sent(place) => {
                let thread = account.threads.entry(place).or_default();
                thread.sending = thread.sending.saturating_sub(1);
            }
            Event::SendFailed(place, message, e) => {
                let thread = account.threads.entry(place).or_default();
                thread.sending = thread.sending.saturating_sub(1);
                thread.restore(message);
                self.error = format!("Not sent, it is back in the text box: {e}");
            }
            // Answers that come late, after the search or the place was left, are dropped.
            Event::Found(place, msgs) => {
                if account.searching && account.open.as_ref().and_then(Open::place) == Some(place) {
                    account.results = Some(msgs);
                }
            }
            Event::Around(place, id, msgs) => {
                if account.open.as_ref().and_then(Open::place) == Some(place) {
                    account.stop_searching();
                    account.results = Some(msgs);
                    account.jump = Some(id);
                    account.found = Some(id);
                }
            }
            Event::Forwarded(name) => {
                self.notice = Some((format!("Forwarded to {name}"), None));
            }
            Event::Draft(place, text) => {
                account.threads.entry(place).or_default().set_draft(text);
            }
            Event::Pinned(id, pinned) => {
                if let Some(chat) = account.chat(id) {
                    chat.pinned = pinned;
                    account.sort_chats();
                }
            }
            Event::Archived(id, archived) => {
                if let Some(chat) = account.chat(id) {
                    chat.archived = archived;
                }
            }
            Event::Folders(folders) => {
                // The same folder stays selected when they are reordered elsewhere.
                if let Tab::Folder(i) = account.tab {
                    let chosen = account.folders[i].id;
                    let now = folders.iter().position(|f| f.id == chosen);
                    account.tab = now.map_or(Tab::All, Tab::Folder);
                }
                account.folders = folders;
            }
            Event::Topics(peer, mut topics) => {
                topics.sort_by_key(|t| std::cmp::Reverse((t.pinned, t.date)));
                for topic in &mut topics {
                    let draft = std::mem::take(&mut topic.draft);
                    let place = (peer, topic.id);
                    if !draft.is_empty() || account.threads.contains_key(&place) {
                        account.threads.entry(place).or_default().set_draft(draft);
                    }
                }
                account.topics.insert(peer, topics);
            }
            Event::Info(peer, info) => {
                if let Some((open, _, slot)) = &mut account.info
                    && open.id == peer
                {
                    *slot = Some(info);
                }
            }
            Event::Poll(id, results) => {
                let threads = account.threads.values_mut().flat_map(|t| &mut t.msgs);
                let all = threads.chain(account.results.iter_mut().flatten());
                for poll in all.filter_map(|m| m.poll.as_mut()).filter(|p| p.id == id) {
                    poll.update(&results);
                }
            }
            Event::Avatar(peer, image) => {
                let texture = self
                    .ui
                    .1
                    .load_texture("avatar", image, TextureOptions::LINEAR);
                account.avatars.insert(peer, Some(texture));
            }
            Event::View(id, image) => {
                if account.viewer.as_ref().is_some_and(|(open, _)| *open == id) {
                    account.viewer = image.map(|image| {
                        let ctx = &self.ui.1;
                        let texture = ctx.load_texture("view", image, TextureOptions::LINEAR);
                        (id, Some(texture))
                    });
                }
            }
            Event::Voice(id, sound) => {
                // Unless it was stopped or another one was started in the meantime.
                if account
                    .voice
                    .as_ref()
                    .is_some_and(|v| v.0 == id && v.1.is_none())
                {
                    account.voice = match sound {
                        Ok(sound) => {
                            let seconds = sound.seconds;
                            platform::play_sound(sound);
                            Some((id, Some((Instant::now(), seconds))))
                        }
                        Err(e) => {
                            self.error = format!("Can't play this voice message: {e}");
                            None
                        }
                    };
                }
            }
            Event::People(query, people) => {
                if account.filter.trim() == query {
                    if people.is_empty() {
                        self.notice = Some(("Nobody found with that name".into(), None));
                    }
                    account.people = people;
                }
            }
            Event::Photo(peer, id, image) => {
                if let Some(image) = image
                    && account.open.as_ref().is_some_and(|o| o.peer.id == peer)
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
            let (peer, topic, name, _) = toasts.swap_remove(count - 1);
            toasts = vec![(peer, topic, name, format!("{count} new messages"))];
        }
        for (peer, topic, name, text) in toasts {
            let (ui, chat) = (self.ui.clone(), name.clone());
            platform::notify(name, text, move || {
                ui.send(Event::Open(peer, chat.clone(), topic));
                platform::show_window(&ui.1);
            });
        }
    }
}

impl App {
    /// Saves drafts once typing pauses, and notices when a voice message is over.
    fn tick(&mut self, ctx: &egui::Context) {
        let mut drafts = Vec::new();
        for ((_, topic), thread) in &mut self.account.threads {
            let Some((since, peer)) = thread.typed else {
                continue;
            };
            if since.elapsed() < PAUSE {
                ctx.request_repaint_after(PAUSE);
                continue;
            }
            thread.typed = None;
            let text = thread.unsent().clone();
            if text != thread.draft {
                thread.draft.clone_from(&text);
                drafts.push(Cmd::Draft(peer, *topic, text));
            }
        }
        for draft in drafts {
            self.send(draft);
        }
        if let Some((_, Some((since, seconds)))) = self.account.voice {
            if since.elapsed().as_secs_f32() >= seconds {
                self.account.voice = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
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
        self.tick(ctx);
        // Here and not in `ui`, which doesn't run while the window is hidden.
        self.ask_before_closing(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.hidden = false;
        #[cfg(windows)]
        if (std::mem::take(&mut self.start_hidden) || ui.input(|i| i.viewport().close_requested()))
            && self.hides_on_close()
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
    // Before there is a window: closing a second one would only hide it next to the clock.
    let _lock = match backend::lock() {
        Ok(lock) => lock,
        Err(e) => {
            platform::alert(&e.to_string());
            return Ok(());
        }
    };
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
                app.start_hidden = std::env::args().any(|arg| arg == platform::HIDDEN);
            }
            Ok(Box::new(app))
        }),
    )
}
