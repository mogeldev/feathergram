use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc::Sender};
use std::time::Duration;
use std::{fs, future, io, thread};

use eframe::egui::{Color32, ColorImage, Context};
use grammers_client::client::PasswordToken;
use grammers_client::media::{ChatPhoto, Document, Downloadable, Media, PhotoSize};
use grammers_client::message::{InputMessage, InputReactions, Message};
use grammers_client::peer::{Peer, User};
use grammers_client::sender::SenderPoolFatHandle;
use grammers_client::tl::enums::auth::LoginToken;
use grammers_client::update::Update;
use grammers_client::{Client, InvocationError, SenderPool, SignInError, tl};
use grammers_session::types::{PeerId, PeerInfo, PeerKind, PeerRef};
use grammers_session::updates::UpdatesLike;
use jiff::tz::TimeZone;
use qrcodegen::{QrCode, QrCodeEcc};
use tokio::sync::mpsc::{Receiver, UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::sleep;

use crate::markup::{self, Style};
use crate::vault::{self, Vault};
use crate::voice::{self, Sound};

pub const PAGE: usize = 50;
const RETRY: Duration = Duration::from_secs(5);
/// Telegram recompresses photos and refuses bigger ones, those go out as files.
const MAX_PHOTO: u64 = 10_000_000;
/// Of anything we show or play, bigger files can still be saved.
const MAX_SHOWN: usize = 20_000_000;
/// Longest side of a picture on screen, more would only cost memory.
const LARGE: u32 = 2560;

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(PartialEq)]
pub enum Step {
    Api,
    Qr(QrCode),
    Phone,
    Code,
    Password(String),
}

/// A chat and the topic in it, 0 if the chat has none.
pub type Place = (PeerId, i32);

#[derive(Clone, PartialEq, Debug)]
pub enum Attachment {
    File(PathBuf),
    /// From the clipboard, never written to disk.
    Picture(Arc<ColorImage>),
}

/// What is in the text box: a new message, a reply or an edit.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Outgoing {
    pub text: String,
    pub files: Vec<Attachment>,
    /// Message id and a snippet of it.
    pub reply_to: Option<(i32, String)>,
    pub edit: Option<i32>,
}

pub enum Cmd {
    /// Answer to the last `Event::Ask`; empty means go back.
    Input(String),
    /// `before` is a message id, 0 for the latest page.
    Load {
        peer: PeerRef,
        topic: i32,
        before: i32,
    },
    /// The messages around this one.
    Around(PeerRef, i32, i32),
    /// Up to this message id, which only topics need.
    Read(PeerRef, i32, i32),
    Send(PeerRef, i32, Outgoing),
    Forward {
        from: PeerRef,
        id: i32,
        to: PeerRef,
        name: String,
    },
    Draft(PeerRef, i32, String),
    Mute(PeerRef, bool),
    Pin(PeerRef, bool),
    Archive(PeerRef, bool),
    Topics(PeerRef),
    Info(PeerRef),
    /// No options take the vote back.
    Vote(PeerRef, i32, Vec<Vec<u8>>),
    /// The id of the picture, for the chat list.
    Avatar(PeerRef, i64),
    /// A picture in full size.
    View(PeerRef, i32, Picture),
    Voice(PeerRef, i32, Box<Media>),
    Delete(PeerRef, i32),
    /// `None` takes the reaction back.
    React(PeerRef, i32, Option<String>),
    SearchChat(PeerRef, i32, String),
    FindPeople(String),
    Photo(PeerRef, i32, Picture),
    Save(PeerRef, i32, Box<Media>, String),
    LogOut,
}

pub enum Event {
    Ask(Step),
    Ready,
    LoggedOut,
    Error(String),
    Saved(Result<PathBuf, String>),
    /// `true` on the last page.
    Chats(Vec<Chat>, bool),
    /// Chat, name and topic, from a notification.
    Open(PeerRef, String, i32),
    Picked(Place, Vec<PathBuf>),
    Unread(PeerId, i32),
    ReadByThem(PeerId, i32),
    Mute(PeerId, Option<i32>),
    DefaultMute(Scope, i32),
    History {
        place: Place,
        before: i32,
        page: Vec<Msg>,
    },
    HistoryFailed(Place, String),
    /// The messages around the one with this id.
    Around(Place, i32, Vec<Msg>),
    New(Chat, Msg),
    Edited(PeerId, Msg),
    Deleted(Option<PeerId>, Vec<i32>),
    /// `true` if Telegram left out which reactions are ours.
    Reactions(PeerId, i32, Vec<Reaction>, bool),
    Sent(Place),
    SendFailed(Place, Outgoing, String),
    Forwarded(String),
    Draft(Place, String),
    Pinned(PeerId, bool),
    Archived(PeerId, bool),
    Folders(Vec<Folder>),
    Topics(PeerId, Vec<Topic>),
    Info(PeerId, Info),
    Poll(i64, Box<tl::types::PollResults>),
    Avatar(PeerId, ColorImage),
    View(i32, Option<ColorImage>),
    Voice(i32, Result<Sound, String>),
    Found(Place, Vec<Msg>),
    /// With what was searched for.
    People(String, Vec<Chat>),
    Photo(PeerId, i32, Option<ColorImage>),
}

/// Telegram has separate default notification settings for each.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    Users,
    Groups,
    Channels,
}

pub struct Chat {
    pub peer: PeerRef,
    pub name: String,
    pub scope: Scope,
    pub pinned: bool,
    pub unread: i32,
    pub date: i64,
    /// Our messages up to this id were read.
    pub read_by_them: i32,
    /// Unix time, `None` follows the default of the scope.
    pub mute_until: Option<i32>,
    pub archived: bool,
    pub contact: bool,
    pub bot: bool,
    /// Split into topics.
    pub forum: bool,
    /// Id of the last message and what it says.
    pub last: (i32, String),
    pub draft: String,
    pub avatar: Option<i64>,
}

/// One of the user's own chat folders.
#[derive(Default)]
pub struct Folder {
    pub id: i32,
    pub name: String,
    pub include: Vec<PeerId>,
    pub exclude: Vec<PeerId>,
    pub contacts: bool,
    pub strangers: bool,
    pub groups: bool,
    pub channels: bool,
    pub bots: bool,
    pub no_muted: bool,
    pub no_read: bool,
    pub no_archived: bool,
}

impl Folder {
    pub fn contains(&self, chat: &Chat, muted: bool) -> bool {
        let kind = match chat.scope {
            Scope::Channels => self.channels,
            Scope::Groups => self.groups,
            Scope::Users if chat.bot => self.bots,
            Scope::Users if chat.contact => self.contacts,
            Scope::Users => self.strangers,
        };
        let hidden = self.no_muted && muted
            || self.no_read && chat.unread == 0
            || self.no_archived && chat.archived;
        !self.exclude.contains(&chat.peer.id)
            && (self.include.contains(&chat.peer.id) || kind && !hidden)
    }
}

pub struct Topic {
    pub id: i32,
    pub name: String,
    pub pinned: bool,
    pub unread: i32,
    pub date: i64,
    pub last: String,
    pub draft: String,
}

pub struct Info {
    pub about: String,
    /// Username, phone number, number of members.
    pub facts: Vec<String>,
    pub members: Vec<Chat>,
}

#[derive(Clone)]
pub enum Picture {
    Size(PhotoSize),
    File(Box<Media>),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Answer {
    pub text: String,
    pub option: Vec<u8>,
    pub voters: i32,
    pub mine: bool,
    pub correct: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Poll {
    pub id: i64,
    pub question: String,
    pub answers: Vec<Answer>,
    pub total: i32,
    pub multiple: bool,
    pub quiz: bool,
    pub closed: bool,
    /// Everybody can see who voted for what.
    pub public: bool,
    pub can_undo: bool,
    /// Came without what we chose.
    pub min: bool,
}

impl Poll {
    pub fn voted(&self) -> bool {
        self.answers.iter().any(|a| a.mine)
    }

    pub fn update(&mut self, results: &tl::types::PollResults) {
        self.total = results.total_voters.unwrap_or(self.total);
        for tl::enums::PollAnswerVoters::Voters(new) in results.results.iter().flatten() {
            for answer in self.answers.iter_mut().filter(|a| a.option == new.option) {
                answer.voters = new.voters.unwrap_or(answer.voters);
                // Updates for everybody don't say what we chose.
                if !results.min {
                    answer.mine = new.chosen;
                    answer.correct = new.correct;
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Text,
    Photo,
    Sticker,
    File,
    /// With its length in seconds.
    Voice(i32),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Reaction {
    pub emoji: String,
    pub count: i32,
    pub mine: bool,
}

#[derive(Clone)]
pub struct Msg {
    pub id: i32,
    pub topic: i32,
    pub kind: Kind,
    pub out: bool,
    pub silent: bool,
    pub sender: Option<String>,
    /// Stands in for whatever is not text, such as "[poll]" or a file name.
    pub tag: String,
    pub text: String,
    /// Byte ranges of `text`.
    pub links: Vec<(Range<usize>, String)>,
    pub styles: Vec<(Range<usize>, Style)>,
    /// The text to edit, with signs for bold and the like. `None` if that would lose formatting.
    pub source: Option<String>,
    /// The message this one replies to.
    pub quote: Option<(i32, String)>,
    /// "Forwarded", with a name if Telegram gives one.
    pub forwarded: Option<String>,
    pub photo: Option<(Picture, [f32; 2])>,
    /// For looking at it in full size.
    pub large: Option<Picture>,
    pub poll: Option<Poll>,
    /// What to download and under which name.
    pub file: Option<(Box<Media>, String)>,
    pub reactions: Vec<Reaction>,
    /// The reactions don't say which are ours.
    pub min_reactions: bool,
    pub time: String,
}

/// For a copy of the reactions made for everybody: ours stay as we know them.
pub fn keep_mine(new: &mut [Reaction], old: &[Reaction]) {
    for r in new {
        r.mine = old.iter().any(|o| o.mine && o.emoji == r.emoji);
    }
}

impl Msg {
    /// An edited message can come without what we chose ourselves.
    pub fn keep_marks(&mut self, old: &Msg) {
        if self.min_reactions {
            keep_mine(&mut self.reactions, &old.reactions);
        }
        if let (Some(poll), Some(old)) = (&mut self.poll, &old.poll)
            && poll.min
        {
            for answer in &mut poll.answers {
                if let Some(old) = old.answers.iter().find(|a| a.option == answer.option) {
                    (answer.mine, answer.correct) = (old.mine, old.correct);
                }
            }
        }
    }

    pub fn snippet(&self) -> String {
        let text = if self.text.is_empty() {
            &self.tag
        } else {
            &self.text
        };
        let line = text.lines().next().unwrap_or_default();
        match line.char_indices().nth(80) {
            Some((end, _)) => format!("{}…", &line[..end]),
            None => line.to_string(),
        }
    }

    /// For the chat list.
    pub fn preview(&self) -> String {
        match &self.sender {
            _ if self.out => format!("You: {}", self.snippet()),
            Some(sender) => format!("{sender}: {}", self.snippet()),
            None => self.snippet(),
        }
    }
}

#[derive(Clone)]
pub struct Ui(pub Sender<Event>, pub Context);

impl Ui {
    pub fn send(&self, event: Event) {
        let _ = self.0.send(event);
        self.1.request_repaint();
    }

    fn error(&self, e: impl ToString) {
        self.send(Event::Error(e.to_string()));
    }
}

pub fn is_channel(peer: PeerId) -> bool {
    peer.kind() == PeerKind::Channel
}

pub fn start(ui: Ui, mut cmds: UnboundedReceiver<Cmd>) {
    thread::spawn(move || {
        loop {
            // A new runtime each time, dropping the old one stops everything of the last login.
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(Error::from)
                .and_then(|runtime| runtime.block_on(run(&mut cmds, &ui)));
            match result {
                Ok(()) => ui.send(Event::LoggedOut),
                Err(e) => return ui.error(e),
            }
        }
    });
}

fn parse_api(s: &str) -> Option<(i32, String)> {
    let (id, hash) = s.trim().split_once(':')?;
    let hash = hash.trim();
    let valid = hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_hexdigit());
    Some((id.trim().parse().ok()?, valid.then(|| hash.to_string())?))
}

fn private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(dir)
}

fn home() -> io::Result<PathBuf> {
    std::env::home_dir().ok_or_else(|| io::Error::other("no home folder"))
}

async fn input(cmds: &mut UnboundedReceiver<Cmd>) -> String {
    loop {
        match cmds.recv().await {
            Some(Cmd::Input(s)) => return s,
            Some(_) => {}
            None => future::pending().await, // the window closed, the process is exiting
        }
    }
}

/// Only fails when the API key itself is refused.
async fn login(
    client: &Client,
    handle: &SenderPoolFatHandle,
    hash: &str,
    cmds: &mut UnboundedReceiver<Cmd>,
    updates: &mut Receiver<UpdatesLike>,
    ui: &Ui,
) -> Result<(), InvocationError> {
    loop {
        match client.is_authorized().await {
            Ok(true) => return Ok(()),
            Ok(false) => break,
            Err(e) if e.is("API_ID_*") => return Err(e),
            Err(e) => {
                ui.error(e);
                sleep(RETRY).await;
            }
        }
    }
    loop {
        if login_qr(client, handle, hash, cmds, updates, ui).await?
            || login_phone(client, hash, cmds, ui).await?
        {
            return Ok(());
        }
    }
}

/// `Ok(false)` means use the phone number instead.
async fn login_qr(
    client: &Client,
    handle: &SenderPoolFatHandle,
    hash: &str,
    cmds: &mut UnboundedReceiver<Cmd>,
    updates: &mut Receiver<UpdatesLike>,
    ui: &Ui,
) -> Result<bool, InvocationError> {
    loop {
        match export_token(client, handle, hash).await {
            Ok(LoginToken::Token(token)) => {
                let url = format!("tg://login?token={}", base64url(&token.token));
                let code = QrCode::encode_text(&url, QrCodeEcc::Medium)
                    .expect("a login token fits in a QR code");
                ui.send(Event::Ask(Step::Qr(code)));
                // The clamp covers a wrong local clock; codes live for about 30 seconds.
                let left = i64::from(token.expires) - jiff::Timestamp::now().as_second();
                tokio::select! {
                    _ = input(cmds) => return Ok(false),
                    // Before login the only update that matters is "the code was scanned".
                    Some(_) = updates.recv() => {}
                    _ = sleep(Duration::from_secs(left.clamp(5, 30) as u64)) => {}
                }
            }
            Ok(LoginToken::Success(done)) => {
                if let tl::enums::auth::Authorization::Authorization(_) = done.authorization {
                    return Ok(true);
                }
                ui.error(SignInError::SignUpRequired);
                return Ok(false);
            }
            Ok(LoginToken::MigrateTo(_)) => {} // moved twice in a row, start over
            Err(e) if e.is("SESSION_PASSWORD_NEEDED") => {
                return Ok(password(client, cmds, ui).await);
            }
            Err(e) if e.is("API_ID_*") => return Err(e),
            Err(e) => {
                ui.error(e);
                return Ok(false);
            }
        }
    }
}

async fn export_token(
    client: &Client,
    handle: &SenderPoolFatHandle,
    hash: &str,
) -> Result<LoginToken, InvocationError> {
    let request = tl::functions::auth::ExportLoginToken {
        api_id: handle.api_id,
        api_hash: hash.to_string(),
        except_ids: Vec::new(),
    };
    let to = match client.invoke(&request).await? {
        LoginToken::MigrateTo(to) => to,
        token => return Ok(token),
    };
    // The account lives in another datacenter, finish the login there.
    handle.disconnect_from_dc(handle.session.home_dc_id()?);
    handle.session.set_home_dc_id(to.dc_id).await?;
    let request = tl::functions::auth::ImportLoginToken { token: to.token };
    client.invoke(&request).await
}

/// `Ok(false)` means go back to the QR code.
async fn login_phone(
    client: &Client,
    hash: &str,
    cmds: &mut UnboundedReceiver<Cmd>,
    ui: &Ui,
) -> Result<bool, InvocationError> {
    'phone: loop {
        ui.send(Event::Ask(Step::Phone));
        let phone = input(cmds).await;
        if phone.is_empty() {
            return Ok(false);
        }
        let token = match client.request_login_code(phone.trim(), hash).await {
            Ok(token) => token,
            Err(e) if e.is("API_ID_*") => return Err(e),
            Err(e) => {
                ui.error(e);
                continue;
            }
        };
        loop {
            ui.send(Event::Ask(Step::Code));
            let code = input(cmds).await;
            if code.is_empty() {
                continue 'phone;
            }
            match client.sign_in(&token, code.trim()).await {
                Ok(_) => return Ok(true),
                Err(SignInError::PasswordRequired(_)) => {
                    if password(client, cmds, ui).await {
                        return Ok(true);
                    }
                    continue 'phone;
                }
                Err(e) => {
                    let retry = matches!(e, SignInError::InvalidCode);
                    ui.error(e);
                    if !retry {
                        continue 'phone;
                    }
                }
            }
        }
    }
}

/// Two-step password; `false` means go back.
async fn password(client: &Client, cmds: &mut UnboundedReceiver<Cmd>, ui: &Ui) -> bool {
    loop {
        // Fetched for every attempt, Telegram's challenge is only good once.
        let token = match client.invoke(&tl::functions::account::GetPassword {}).await {
            Ok(password) => PasswordToken::new(password.into()),
            Err(e) => {
                ui.error(e);
                return false;
            }
        };
        let hint = token.hint().unwrap_or("none").to_string();
        ui.send(Event::Ask(Step::Password(hint)));
        let answer = input(cmds).await;
        if answer.is_empty() {
            return false;
        }
        match client.check_password(token, answer).await {
            Ok(_) => return true,
            Err(SignInError::InvalidPassword(_)) => ui.error("Wrong password"),
            Err(e) => {
                ui.error(e);
                return false;
            }
        }
    }
}

/// Unpadded, as Telegram's login links want it.
fn base64url(bytes: &[u8]) -> String {
    const CHARS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let byte = |i| u32::from(c.get(i).copied().unwrap_or(0));
        let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
        for i in 0..=c.len() {
            out.push(CHARS[(bits >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

fn data_dir() -> io::Result<PathBuf> {
    let dir = home()?.join(".tg-client");
    private_dir(&dir)?;
    Ok(dir)
}

/// Keeps a second copy of the app out, for as long as the file is kept.
pub fn lock() -> Result<fs::File, Error> {
    let lock = fs::File::create(data_dir()?.join("lock"))?;
    lock.try_lock().map_err(|e| match e {
        fs::TryLockError::WouldBlock => {
            "The app is already running, look for its icon next to the clock".into()
        }
        fs::TryLockError::Error(e) => Error::from(e),
    })?;
    Ok(lock)
}

/// Telegram no longer takes this login, for example because it was ended on the phone.
fn revoked(e: &InvocationError) -> bool {
    matches!(e, InvocationError::Rpc(e) if e.code == 401)
}

/// Such a login is thrown away like after logging out here, so nothing of it stays on screen.
fn ended(login_file: &Path, ui: &Ui) -> Result<(), Error> {
    ui.error("Telegram ended this login, please log in again");
    Ok(fs::remove_file(login_file)?)
}

/// Sends one chat's texts one after another, so they arrive in the order they were typed.
/// A queue for each chat: one that has to wait, as in slow mode, doesn't hold back the others.
fn outbox(client: Client, ui: Ui) -> UnboundedSender<(PeerRef, i32, Outgoing)> {
    let (outbox, mut queue) = unbounded_channel::<(PeerRef, i32, Outgoing)>();
    tokio::spawn(async move {
        while let Some((peer, topic, message)) = queue.recv().await {
            deliver(&client, &ui, peer, topic, message).await;
        }
    });
    outbox
}

/// Runs until the user logs out.
async fn run(cmds: &mut UnboundedReceiver<Cmd>, ui: &Ui) -> Result<(), Error> {
    let dir = data_dir()?;
    let api_file = dir.join("api");
    let login_file = dir.join("login");
    // Version 0.1 stored the key as plain text.
    let mut saved = vault::read(&api_file)
        .ok()
        .flatten()
        .or_else(|| fs::read(&api_file).ok())
        .and_then(|bytes| parse_api(&String::from_utf8_lossy(&bytes)));
    let (client, handle, updates) = loop {
        let (id, hash) = match saved.take() {
            Some(api) => api,
            None => loop {
                ui.send(Event::Ask(Step::Api));
                match parse_api(&input(cmds).await) {
                    Some(api) => break api,
                    None => ui.error("api_id is a number, api_hash is 32 letters and digits"),
                }
            },
        };
        let session = match Vault::open(login_file.clone()).await {
            Ok(session) => session,
            Err(e) => {
                ui.error(format!(
                    "The saved login can't be used, please log in again: {e}"
                ));
                fs::rename(&login_file, dir.join("login.unreadable"))?;
                Vault::open(login_file.clone()).await?
            }
        };
        let SenderPool {
            runner,
            handle,
            mut updates,
        } = SenderPool::new(Arc::new(session), id);
        let client = Client::new(handle.clone());
        let runner = tokio::spawn(runner.run());
        match login(&client, &handle, &hash, cmds, &mut updates, ui).await {
            Ok(()) => {
                vault::write(&api_file, format!("{id}:{hash}").as_bytes())?;
                break (client, handle, updates);
            }
            Err(e) => ui.error(e),
        }
        runner.abort();
    };
    // The unencrypted login of version 0.1, replaced by the one we just made.
    for old in ["session", "session-wal", "session-shm", "session-journal"] {
        let _ = fs::remove_file(dir.join(old));
    }
    // The update stream needs to know who we are.
    let me = loop {
        match client.get_me().await {
            Ok(me) => break Peer::User(me),
            Err(e) if revoked(&e) => return ended(&login_file, ui),
            // The network can drop right after logging in, the app must not stop for that.
            Err(e) => {
                ui.error(e);
                sleep(RETRY).await;
            }
        }
    };
    handle.session.cache_peer(PeerInfo::from(&me)).await?;
    ui.send(Event::Ready);
    let my_id = me.id();

    let mut updates = client.stream_updates(updates, Default::default()).await?;
    // Only returns once the login is no longer good.
    let mut listening = tokio::spawn({
        let (client, ui) = (client.clone(), ui.clone());
        async move {
            loop {
                match updates.next().await {
                    Ok(update) => on_update(update, &client, &ui, me.id()).await,
                    Err(e) if revoked(&e) => return,
                    Err(e) => {
                        ui.error(e);
                        sleep(RETRY).await;
                    }
                }
            }
        }
    });
    tokio::spawn(load_chats(client.clone(), ui.clone()));
    tokio::spawn(load_folders(client.clone(), ui.clone(), my_id));

    let mut outboxes = HashMap::new();
    loop {
        let cmd = tokio::select! {
            cmd = cmds.recv() => cmd,
            done = &mut listening => {
                done?;
                return ended(&login_file, ui);
            }
        };
        let Some(cmd) = cmd else { break };
        let (client, ui) = (client.clone(), ui.clone());
        match cmd {
            Cmd::Send(peer, topic, message) if message.files.is_empty() => {
                let outbox = outboxes
                    .entry(peer.id)
                    .or_insert_with(|| outbox(client, ui));
                outbox.send((peer, topic, message))?
            }
            Cmd::LogOut => match client.sign_out().await {
                // A login that is already gone counts as logged out.
                Err(e) if !revoked(&e) => ui.error(format!("Still logged in: {e}")),
                _ => {
                    fs::remove_file(&login_file)?;
                    return Ok(());
                }
            },
            cmd => {
                let handle = handle.clone();
                tokio::spawn(async move {
                    if let Err(e) = perform(cmd, &client, &handle, &ui).await {
                        ui.error(e);
                    }
                });
            }
        }
    }
    future::pending().await // the window closed, the process is exiting
}

async fn perform(
    cmd: Cmd,
    client: &Client,
    handle: &SenderPoolFatHandle,
    ui: &Ui,
) -> Result<(), Error> {
    match cmd {
        Cmd::Input(_) | Cmd::LogOut => {}
        Cmd::Send(peer, topic, message) => deliver(client, ui, peer, topic, message).await,
        Cmd::Read(peer, 0, _) => client.mark_as_read(peer).await?,
        Cmd::Read(peer, topic, read_max_id) => {
            let peer = peer.into();
            let request = tl::functions::messages::ReadDiscussion {
                peer,
                msg_id: topic,
                read_max_id,
            };
            client.invoke(&request).await?;
        }
        Cmd::Load {
            peer,
            topic,
            before,
        } => {
            let place = (peer.id, topic);
            ui.send(match history(client, peer, topic, before).await {
                Ok(page) => Event::History {
                    place,
                    before,
                    page,
                },
                Err(e) => Event::HistoryFailed(place, e.to_string()),
            });
        }
        Cmd::Around(peer, topic, id) => {
            let newer = PAGE as i32 / 2;
            let messages = raw_page(client, peer, topic, id, -newer).await?;
            let mut page = page(client, peer, &messages).await?;
            page.sort_by_key(|m| m.id);
            if page.iter().all(|m| m.id != id) {
                return Err("That message no longer exists".into());
            }
            ui.send(Event::Around((peer.id, topic), id, page));
        }
        Cmd::Forward { from, id, to, name } => {
            let sent = client.forward_messages(to, &[id], from).await?;
            for message in sent.iter().flatten() {
                on_message(message, ui).await;
            }
            ui.send(Event::Forwarded(name));
        }
        Cmd::Draft(peer, topic, text) => {
            let (message, entities) = markup::parse(&text);
            client
                .invoke(&tl::functions::messages::SaveDraft {
                    no_webpage: false,
                    invert_media: false,
                    reply_to: (topic != 0).then(|| {
                        tl::types::InputReplyToMessage {
                            reply_to_msg_id: topic,
                            top_msg_id: Some(topic),
                            reply_to_peer_id: None,
                            quote_text: None,
                            quote_entities: None,
                            quote_offset: None,
                            monoforum_peer_id: None,
                            todo_item_id: None,
                            poll_option: None,
                            quote_rich: None,
                        }
                        .into()
                    }),
                    peer: peer.into(),
                    message,
                    entities: Some(entities).filter(|e| !e.is_empty()),
                    media: None,
                    effect: None,
                    suggested_post: None,
                    rich_message: None,
                })
                .await?;
        }
        Cmd::Mute(peer, on) => {
            let notify = || {
                let peer = peer.into();
                tl::types::InputNotifyPeer { peer }.into()
            };
            let request = tl::functions::account::GetNotifySettings { peer: notify() };
            // Whatever is left out goes back to its default, such as the sound.
            let tl::enums::PeerNotifySettings::Settings(old) = client.invoke(&request).await?;
            let mute_until = Some(if on { i32::MAX } else { 0 });
            let settings = tl::types::InputPeerNotifySettings {
                show_previews: old.show_previews,
                silent: old.silent,
                mute_until,
                sound: old.other_sound,
                stories_muted: old.stories_muted,
                stories_hide_sender: old.stories_hide_sender,
                stories_sound: old.stories_other_sound,
            };
            client
                .invoke(&tl::functions::account::UpdateNotifySettings {
                    peer: notify(),
                    settings: settings.into(),
                })
                .await?;
            ui.send(Event::Mute(peer.id, mute_until));
        }
        Cmd::Pin(peer, pinned) => {
            let dialog = tl::types::InputDialogPeer { peer: peer.into() }.into();
            let request = tl::functions::messages::ToggleDialogPin {
                pinned,
                peer: dialog,
            };
            client.invoke(&request).await?;
            ui.send(Event::Pinned(peer.id, pinned));
        }
        Cmd::Archive(peer, archived) => {
            let folder = tl::types::InputFolderPeer {
                peer: peer.into(),
                folder_id: archived as i32,
            };
            let folder_peers = vec![folder.into()];
            let request = tl::functions::folders::EditPeerFolders { folder_peers };
            client.invoke(&request).await?;
            ui.send(Event::Archived(peer.id, archived));
        }
        Cmd::Topics(peer) => ui.send(Event::Topics(peer.id, topics(client, peer).await?)),
        Cmd::Info(peer) => ui.send(Event::Info(peer.id, info(client, peer).await?)),
        Cmd::Vote(peer, id, options) => {
            let request = tl::functions::messages::SendVote {
                peer: peer.into(),
                msg_id: id,
                options,
            };
            client.invoke(&request).await?;
            refresh(client, ui, peer, id).await?;
        }
        Cmd::Avatar(peer, photo_id) => {
            let location = tl::types::InputPeerPhotoFileLocation {
                big: false,
                peer: peer.into(),
                photo_id,
            };
            let raw = location.into();
            // The chat list works without it, no need to bother anybody with an error.
            if let Ok(image) = load_picture(client, &ChatPhoto { raw }, 64).await {
                ui.send(Event::Avatar(peer.id, image));
            }
        }
        Cmd::View(peer, id, picture) => {
            let mut image = picture.load(client).await;
            if let Err(e) = &image
                && let Some(picture) = fresh(client, ui, peer, id, e).await.and_then(|m| m.large)
            {
                image = picture.load(client).await;
            }
            if let Err(e) = &image {
                ui.error(format!("Photo not loaded: {e}"));
            }
            ui.send(Event::View(id, image.ok()));
        }
        Cmd::Voice(peer, id, media) => {
            let mut bytes = download(client, &*media).await;
            if let Err(e) = &bytes
                && let Some((media, _)) = fresh(client, ui, peer, id, e).await.and_then(|m| m.file)
            {
                bytes = download(client, &*media).await;
            }
            let sound = async {
                let bytes = bytes?;
                tokio::task::spawn_blocking(move || voice::decode(&bytes)).await?
            };
            let sound = sound.await.map_err(|e| e.to_string());
            ui.send(Event::Voice(id, sound));
        }
        Cmd::Delete(peer, id) => {
            client.delete_messages(peer, &[id]).await?;
            let channel = is_channel(peer.id).then_some(peer.id);
            ui.send(Event::Deleted(channel, vec![id]));
        }
        Cmd::React(peer, id, emoji) => {
            let reaction = emoji.map_or_else(InputReactions::remove, InputReactions::emoticon);
            client.send_reactions(peer, id, reaction).await?;
            refresh(client, ui, peer, id).await?;
        }
        Cmd::SearchChat(peer, topic, query) => {
            let mut found = client.search_messages(peer).query(&query);
            let mut page = Vec::new();
            // Telegram searches every topic of a forum, so read on until this one has a page.
            // shortcut: gives up after 1000 matches of the whole forum, ask Telegram for one topic
            // (top_msg_id of messages.Search) if quiet topics come up short
            let mut left = 1000;
            while page.len() < PAGE
                && left > 0
                && let Some(message) = found.next().await?
            {
                left -= 1;
                let message = to_msg(&message);
                if message.topic == topic {
                    page.push(message);
                }
            }
            page.reverse();
            ui.send(Event::Found((peer.id, topic), page));
        }
        Cmd::FindPeople(query) => {
            let tl::enums::contacts::Found::Found(found) = client
                .invoke(&tl::functions::contacts::Search {
                    broadcasts: false,
                    bots: false,
                    q: query.trim_start_matches('@').to_string(),
                    limit: 20,
                })
                .await?;
            let mut people = Vec::new();
            for user in found.users {
                let peer = Peer::User(User::from_raw(client, user));
                handle.session.cache_peer(PeerInfo::from(&peer)).await?;
                if let Some(peer_ref) = peer.to_ref().await? {
                    let mut chat = chat(peer_ref, Some(&peer));
                    // Under the name, so the name stays right if a chat starts with them.
                    if let Some(username) = peer.username() {
                        chat.last.1 = format!("@{username}");
                    }
                    people.push(chat);
                }
            }
            ui.send(Event::People(query, people));
        }
        Cmd::Photo(peer, id, size) => {
            let mut image = size.load(client).await;
            if let Err(e) = &image
                && let Some((size, _)) = fresh(client, ui, peer, id, e).await.and_then(|m| m.photo)
            {
                image = size.load(client).await;
            }
            if let Err(e) = &image {
                ui.error(format!("Photo not loaded: {e}"));
            }
            ui.send(Event::Photo(peer.id, id, image.ok()));
        }
        Cmd::Save(peer, id, media, name) => {
            let dir = home()?.join("Downloads");
            fs::create_dir_all(&dir)?;
            // Under a unique temporary name until complete, so nobody opens half a file.
            let unique = jiff::Timestamp::now().as_nanosecond();
            let part = dir.join(format!("{name}.{unique}.part"));
            let mut saved = client.download_media(&*media, &part).await;
            if let Err(e) = &saved
                && let Some((media, _)) = fresh(client, ui, peer, id, e).await.and_then(|m| m.file)
            {
                saved = client.download_media(&*media, &part).await;
            }
            let path = free_path(&dir, &name);
            if let Err(e) = saved
                .map_err(Error::from)
                .and_then(|()| Ok(fs::rename(&part, &path)?))
            {
                let _ = fs::remove_file(&part);
                ui.send(Event::Saved(Err(format!("{name} not saved: {e}"))));
                return Ok(());
            }
            // Makes Windows warn before running a program somebody sent.
            #[cfg(windows)]
            let _ = fs::write(
                format!("{}:Zone.Identifier", path.display()),
                "[ZoneTransfer]\r\nZoneId=3\r\n",
            );
            ui.send(Event::Saved(Ok(path)));
        }
    }
    Ok(())
}

/// Sends or edits; whatever did not go out returns to the text box.
async fn deliver(client: &Client, ui: &Ui, peer: PeerRef, topic: i32, mut message: Outgoing) {
    let place = (peer.id, topic);
    let event = match try_deliver(client, ui, peer, topic, &mut message).await {
        Ok(()) => Event::Sent(place),
        Err(e) => Event::SendFailed(place, message, e.to_string()),
    };
    ui.send(event);
}

async fn try_deliver(
    client: &Client,
    ui: &Ui,
    peer: PeerRef,
    topic: i32,
    message: &mut Outgoing,
) -> Result<(), Error> {
    let text = |message: &Outgoing| {
        let (text, entities) = markup::parse(message.text.trim());
        // The library leaves link previews off, also when editing a message that has one.
        InputMessage::new()
            .text(text)
            .fmt_entities(entities)
            .link_preview(true)
    };
    if let Some(id) = message.edit {
        return match client.edit_message(peer, id, text(message)).await {
            // The edit itself worked, failing to show it must not bring the text back.
            Ok(()) => {
                if let Err(e) = refresh(client, ui, peer, id).await {
                    ui.error(e);
                }
                Ok(())
            }
            Err(e) if e.is("MESSAGE_NOT_MODIFIED") => Ok(()),
            Err(e) => Err(e.into()),
        };
    }
    loop {
        let reply = message.reply_to.as_ref().map(|(id, _)| *id);
        // Messages without a reply belong to the topic "General", which has the id 1.
        let reply = reply.or((topic > 1).then_some(topic));
        let mut input = text(message).reply_to(reply).clear_draft(true);
        match message.files.first() {
            Some(Attachment::File(path)) => {
                let file = client
                    .upload_file(path)
                    .await
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                input = if is_photo(path) {
                    input.photo(file)
                } else {
                    input.document(file)
                };
            }
            Some(Attachment::Picture(image)) => {
                let image = image.clone();
                let [width, height] = image.resolution();
                let png = tokio::task::spawn_blocking(move || png(&image)).await??;
                let small =
                    png.len() as u64 <= MAX_PHOTO && fits_photo(width as u32, height as u32);
                let (size, name) = (png.len(), "picture.png".into());
                let file = client.upload_stream(&mut &png[..], size, name).await?;
                input = if small {
                    input.photo(file)
                } else {
                    input.document(file)
                };
            }
            None => {}
        }
        let sent = client.send_message(peer, input).await?;
        on_message(&sent, ui).await;
        // Caption and reply belong to the first file only.
        message.text.clear();
        message.reply_to = None;
        if !message.files.is_empty() {
            message.files.remove(0);
        }
        if message.files.is_empty() {
            return Ok(());
        }
    }
}

fn is_photo(path: &Path) -> bool {
    let extension = path.extension().unwrap_or_default().to_ascii_lowercase();
    let size = || {
        let reader = image::ImageReader::open(path).ok()?;
        reader.with_guessed_format().ok()?.into_dimensions().ok()
    };
    ["jpg", "jpeg", "png"].iter().any(|e| extension == *e)
        && fs::metadata(path).is_ok_and(|m| m.len() <= MAX_PHOTO)
        && size().is_some_and(|(width, height)| fits_photo(width, height))
}

/// Telegram refuses photos that are very big, long or thin.
fn fits_photo(width: u32, height: u32) -> bool {
    width.saturating_add(height) <= 10_000
        && width.max(height) <= width.min(height).saturating_mul(20)
}

/// Telegram's ticket to a file runs out after some hours, the message fetched again has a new one.
/// `None` if the download failed for another reason.
async fn fresh(
    client: &Client,
    ui: &Ui,
    peer: PeerRef,
    id: i32,
    error: &impl ToString,
) -> Option<Msg> {
    if !error.to_string().contains("FILE_REFERENCE") {
        return None;
    }
    let found = client.get_messages_by_id(peer, &[id]).await.ok()?;
    let msg = to_msg(found.first()?.as_ref()?);
    ui.send(Event::Edited(peer.id, msg.clone()));
    Some(msg)
}

async fn refresh(client: &Client, ui: &Ui, peer: PeerRef, id: i32) -> Result<(), InvocationError> {
    if let Some(Some(message)) = client.get_messages_by_id(peer, &[id]).await?.first() {
        ui.send(Event::Edited(peer.id, to_msg(message)));
    }
    Ok(())
}

impl Picture {
    async fn load(&self, client: &Client) -> Result<ColorImage, Error> {
        match self {
            Picture::Size(size) => load_picture(client, size, LARGE).await,
            Picture::File(media) => load_picture(client, &**media, LARGE).await,
        }
    }
}

async fn download(client: &Client, file: &impl Downloadable) -> Result<Vec<u8>, Error> {
    let mut download = client.iter_download(file);
    let mut bytes = Vec::new();
    while let Some(chunk) = download.next().await? {
        bytes.extend(chunk);
        if bytes.len() > MAX_SHOWN {
            return Err("too large".into());
        }
    }
    Ok(bytes)
}

async fn load_picture(
    client: &Client,
    file: &impl Downloadable,
    longest: u32,
) -> Result<ColorImage, Error> {
    let bytes = download(client, file).await?;
    tokio::task::spawn_blocking(move || decode(&bytes, longest)).await?
}

fn decode(bytes: &[u8], longest: u32) -> Result<ColorImage, Error> {
    let mut reader = image::ImageReader::new(io::Cursor::new(bytes)).with_guessed_format()?;
    // A small file can claim to be a huge picture.
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 << 20);
    reader.limits(limits);
    let mut image = reader.decode()?;
    if image.width().max(image.height()) > longest {
        image = image.thumbnail(longest, longest);
    }
    let image = image.to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    Ok(ColorImage::from_rgba_unmultiplied(size, &image))
}

fn png(image: &ColorImage) -> Result<Vec<u8>, Error> {
    let [width, height] = image.resolution();
    let pixels = image
        .pixels()
        .iter()
        .flat_map(Color32::to_srgba_unmultiplied);
    let image = image::RgbaImage::from_raw(width as u32, height as u32, pixels.collect());
    let mut png = io::Cursor::new(Vec::new());
    let image = image.ok_or("broken picture")?;
    image.write_to(&mut png, image::ImageFormat::Png)?;
    Ok(png.into_inner())
}

async fn history(
    client: &Client,
    peer: PeerRef,
    topic: i32,
    before: i32,
) -> Result<Vec<Msg>, InvocationError> {
    if topic != 0 {
        return page(
            client,
            peer,
            &raw_page(client, peer, topic, before, 0).await?,
        )
        .await;
    }
    let mut iter = client.iter_messages(peer).offset_id(before).limit(PAGE);
    let mut messages = Vec::with_capacity(PAGE);
    while let Some(message) = iter.next().await? {
        messages.push(message);
    }
    page(client, peer, &messages).await
}

/// Messages before `offset_id`, a negative `add_offset` includes that many from there on.
async fn raw_page(
    client: &Client,
    peer: PeerRef,
    topic: i32,
    offset_id: i32,
    add_offset: i32,
) -> Result<Vec<Message>, InvocationError> {
    use tl::enums::messages::Messages;
    let limit = PAGE as i32;
    let raw = if topic == 0 {
        let request = tl::functions::messages::GetHistory {
            peer: peer.into(),
            offset_id,
            offset_date: 0,
            add_offset,
            limit,
            max_id: 0,
            min_id: 0,
            hash: 0,
        };
        client.invoke(&request).await?
    } else {
        let request = tl::functions::messages::GetReplies {
            peer: peer.into(),
            msg_id: topic,
            offset_id,
            offset_date: 0,
            add_offset,
            limit,
            max_id: 0,
            min_id: 0,
            hash: 0,
        };
        client.invoke(&request).await?
    };
    let raw = match raw {
        Messages::Messages(m) => m.messages,
        Messages::Slice(m) => m.messages,
        Messages::ChannelMessages(m) => m.messages,
        Messages::NotModified(_) => vec![],
    };
    if raw.is_empty() {
        return Ok(vec![]);
    }
    // The library can't attach the senders to raw messages, so it has to fetch them itself.
    let ids: Vec<i32> = raw.iter().map(|m| m.id()).collect();
    let messages = client.get_messages_by_id(peer, &ids).await?;
    Ok(messages.into_iter().flatten().collect())
}

/// What a reply shows of the message it answers.
fn quoted(original: &Message) -> String {
    match original.raw {
        // All that is left of a deleted one.
        tl::enums::Message::Empty(_) => "Deleted message".into(),
        _ => to_msg(original).snippet(),
    }
}

/// Adds what the replies on this page answer to.
async fn page(
    client: &Client,
    peer: PeerRef,
    messages: &[Message],
) -> Result<Vec<Msg>, InvocationError> {
    let mut page: Vec<Msg> = messages.iter().map(to_msg).collect();

    let mut snippets: HashMap<i32, String> = page.iter().map(|m| (m.id, m.snippet())).collect();
    let mut missing: Vec<i32> = messages.iter().filter_map(replies_to).collect();
    missing.retain(|id| !snippets.contains_key(id));
    missing.sort_unstable();
    missing.dedup();
    if !missing.is_empty() {
        for message in client.get_messages_by_id(peer, &missing).await? {
            snippets.extend(message.map(|m| (m.id(), quoted(&m))));
        }
    }
    for (msg, message) in page.iter_mut().zip(messages) {
        msg.quote = replies_to(message).map(|id| {
            let snippet = snippets.get(&id).cloned();
            (id, snippet.unwrap_or("Deleted message".into()))
        });
    }
    Ok(page)
}

fn is_forum(peer: Option<&Peer>) -> bool {
    matches!(peer, Some(Peer::Group(group)) if matches!(&group.raw, tl::enums::Chat::Channel(c) if c.forum))
}

/// Which topic a message is in, 0 outside of forums.
fn topic_of(message: &Message) -> i32 {
    if !is_forum(message.peer()) {
        return 0;
    }
    if let Some(tl::enums::MessageAction::TopicCreate(_)) = message.action() {
        return message.id();
    }
    match message.reply_header() {
        Some(tl::enums::MessageReplyHeader::Header(h)) if h.forum_topic => {
            h.reply_to_top_id.or(h.reply_to_msg_id).unwrap_or(1)
        }
        _ => 1,
    }
}

fn draft(draft: &tl::enums::DraftMessage) -> String {
    match draft {
        tl::enums::DraftMessage::Message(d) => {
            let entities = d.entities.as_deref().unwrap_or_default();
            markup::unparse(&d.message, entities).unwrap_or(d.message.clone())
        }
        tl::enums::DraftMessage::Empty(_) => String::new(),
    }
}

// shortcut: only the first 100 topics, load more pages if somebody is in a bigger forum
async fn topics(client: &Client, peer: PeerRef) -> Result<Vec<Topic>, Error> {
    let request = tl::functions::messages::GetForumTopics {
        peer: peer.into(),
        q: None,
        offset_date: 0,
        offset_id: 0,
        offset_topic: 0,
        limit: 100,
    };
    let tl::enums::messages::ForumTopics::Topics(found) = client.invoke(&request).await?;
    let last = |id| {
        found.messages.iter().find_map(|m| match m {
            tl::enums::Message::Message(m) if m.id == id => Some((m.date, m.message.clone())),
            _ => None,
        })
    };
    let topics = found.topics.iter().filter_map(|topic| match topic {
        tl::enums::ForumTopic::Topic(t) if !t.hidden => {
            let (date, text) = last(t.top_message).unwrap_or((t.date, String::new()));
            Some(Topic {
                id: t.id,
                name: t.title.clone(),
                pinned: t.pinned,
                unread: t.unread_count,
                date: date.into(),
                last: text.lines().next().unwrap_or_default().to_string(),
                draft: t.draft.as_ref().map_or(String::new(), draft),
            })
        }
        _ => None,
    });
    Ok(topics.collect())
}

async fn info(client: &Client, peer: PeerRef) -> Result<Info, Error> {
    let resolved = client.resolve_peer(peer).await?;
    let mut facts = Vec::new();
    facts.extend(resolved.username().map(|name| format!("@{name}")));
    if let Peer::User(user) = &resolved {
        facts.extend(user.phone().map(|phone| format!("+{phone}")));
        let id = peer.into();
        let request = tl::functions::users::GetFullUser { id };
        let tl::enums::users::UserFull::Full(full) = client.invoke(&request).await?;
        let tl::enums::UserFull::Full(user) = full.full_user;
        return Ok(Info {
            about: user.about.unwrap_or_default(),
            facts,
            members: vec![],
        });
    }
    let full = if is_channel(peer.id) {
        let channel = peer.into();
        let request = tl::functions::channels::GetFullChannel { channel };
        client.invoke(&request).await?
    } else {
        let chat_id = peer.id.bare_id().unwrap_or_default();
        let request = tl::functions::messages::GetFullChat { chat_id };
        client.invoke(&request).await?
    };
    let tl::enums::messages::ChatFull::Full(full) = full;
    let (about, count) = match full.full_chat {
        tl::enums::ChatFull::Full(chat) => (chat.about, None),
        tl::enums::ChatFull::ChannelFull(chat) => (chat.about, chat.participants_count),
        _ => (String::new(), None),
    };
    // Many groups and all channels of others keep their members to themselves.
    let mut members = Vec::new();
    let mut found = client.iter_participants(peer);
    while members.len() < 200
        && let Ok(Some(member)) = found.next().await
    {
        use grammers_client::peer::Role;
        let member_peer = Peer::User(member.user);
        if let Some(peer) = member_peer.to_ref().await? {
            let role = match member.role {
                Role::Creator(_) => "Owner",
                Role::Admin(_) => "Admin",
                _ => "",
            };
            members.push(Chat {
                last: (0, role.into()),
                ..chat(peer, Some(&member_peer))
            });
        }
    }
    let count = count.unwrap_or(members.len() as i32);
    facts.push(match members.len() as i32 {
        shown if shown > 0 && shown < count => format!("{count} members, the first {shown}:"),
        _ => format!("{count} members"),
    });
    Ok(Info {
        about,
        facts,
        members,
    })
}

/// Only replies within the same chat; a message in a forum topic is not a reply to the topic.
fn replies_to(message: &Message) -> Option<i32> {
    match message.reply_header()? {
        tl::enums::MessageReplyHeader::Header(h)
            if h.reply_to_peer_id.is_none() && !(h.forum_topic && h.reply_to_top_id.is_none()) =>
        {
            h.reply_to_msg_id
        }
        _ => None,
    }
}

fn mute_until(settings: &tl::enums::PeerNotifySettings) -> Option<i32> {
    let tl::enums::PeerNotifySettings::Settings(settings) = settings;
    settings.mute_until
}

async fn load_folders(client: Client, ui: Ui, me: PeerId) {
    let request = tl::functions::messages::GetDialogFilters {};
    match client.invoke(&request).await {
        Ok(tl::enums::messages::DialogFilters::Filters(found)) => {
            let folders = found.filters.iter().filter_map(|f| folder(f, me));
            ui.send(Event::Folders(folders.collect()));
        }
        Err(e) => ui.error(e),
    }
}

fn folder(filter: &tl::enums::DialogFilter, me: PeerId) -> Option<Folder> {
    use tl::enums::{DialogFilter as Filter, InputPeer as P, TextWithEntities};
    let ids = |peers: &[P]| -> Vec<PeerId> {
        let id = |peer: &P| match peer {
            P::PeerSelf => Some(me),
            P::User(p) => Some(PeerId::user_unchecked(p.user_id)),
            P::Chat(p) => Some(PeerId::chat_unchecked(p.chat_id)),
            P::Channel(p) => Some(PeerId::channel_unchecked(p.channel_id)),
            _ => None,
        };
        peers.iter().filter_map(id).collect()
    };
    Some(match filter {
        Filter::Default => return None,
        Filter::Filter(f) => {
            let TextWithEntities::Entities(title) = &f.title;
            Folder {
                id: f.id,
                name: title.text.clone(),
                include: [ids(&f.pinned_peers), ids(&f.include_peers)].concat(),
                exclude: ids(&f.exclude_peers),
                contacts: f.contacts,
                strangers: f.non_contacts,
                groups: f.groups,
                channels: f.broadcasts,
                bots: f.bots,
                no_muted: f.exclude_muted,
                no_read: f.exclude_read,
                no_archived: f.exclude_archived,
            }
        }
        Filter::Chatlist(f) => {
            let TextWithEntities::Entities(title) = &f.title;
            Folder {
                id: f.id,
                name: title.text.clone(),
                include: [ids(&f.pinned_peers), ids(&f.include_peers)].concat(),
                ..Default::default()
            }
        }
    })
}

async fn load_chats(client: Client, ui: Ui) {
    use tl::enums::InputNotifyPeer as Notify;
    for (scope, peer) in [
        (Scope::Users, Notify::InputNotifyUsers),
        (Scope::Groups, Notify::InputNotifyChats),
        (Scope::Channels, Notify::InputNotifyBroadcasts),
    ] {
        let request = tl::functions::account::GetNotifySettings { peer };
        match client.invoke(&request).await {
            Ok(settings) => {
                let until = mute_until(&settings).unwrap_or(0);
                ui.send(Event::DefaultMute(scope, until));
            }
            Err(e) => ui.error(e),
        }
    }

    let mut dialogs = client.iter_dialogs();
    let mut page = Vec::new();
    loop {
        match dialogs.next().await {
            Ok(Some(dialog)) => {
                let tl::enums::Dialog::Dialog(raw) = &dialog.raw else {
                    continue;
                };
                page.push(Chat {
                    pinned: raw.pinned,
                    unread: raw.unread_count,
                    read_by_them: raw.read_outbox_max_id,
                    mute_until: mute_until(&raw.notify_settings),
                    archived: raw.folder_id == Some(1),
                    draft: raw.draft.as_ref().map_or(String::new(), draft),
                    last: dialog
                        .last_message
                        .as_ref()
                        .map_or_else(Default::default, |m| (m.id(), to_msg(m).preview())),
                    date: dialog
                        .last_message
                        .as_ref()
                        .map_or(0, |m| m.date().as_second()),
                    ..chat(dialog.peer_ref(), Some(dialog.peer()))
                });
                if page.len() == 100 {
                    ui.send(Event::Chats(std::mem::take(&mut page), false));
                }
            }
            Ok(None) => return ui.send(Event::Chats(page, true)),
            Err(e) => {
                ui.error(e);
                sleep(RETRY).await;
            }
        }
    }
}

async fn on_update(update: Update, client: &Client, ui: &Ui, me: PeerId) {
    use tl::enums::DialogPeer;
    use tl::enums::NotifyPeer as Notify;
    use tl::enums::Update as Raw;
    let event = match update {
        Update::NewMessage(message) => return on_message(&message, ui).await,
        Update::MessageEdited(message) => Event::Edited(message.peer_id(), to_msg(&message)),
        Update::MessageDeleted(deletion) => Event::Deleted(
            deletion.channel_id().map(PeerId::channel_unchecked),
            deletion.into_messages(),
        ),
        Update::Raw(raw) => match raw.raw {
            // Chats read on another device.
            Raw::ReadHistoryInbox(u) => Event::Unread(u.peer.into(), u.still_unread_count),
            Raw::ReadChannelInbox(u) => Event::Unread(
                PeerId::channel_unchecked(u.channel_id),
                u.still_unread_count,
            ),
            Raw::ReadHistoryOutbox(u) => Event::ReadByThem(u.peer.into(), u.max_id),
            Raw::ReadChannelOutbox(u) => {
                Event::ReadByThem(PeerId::channel_unchecked(u.channel_id), u.max_id)
            }
            Raw::MessageReactions(u) => {
                let tl::enums::MessageReactions::Reactions(raw) = &u.reactions;
                let min = raw.min;
                Event::Reactions(u.peer.into(), u.msg_id, reactions(&u.reactions), min)
            }
            Raw::DraftMessage(u) => {
                let place = (u.peer.into(), u.top_msg_id.unwrap_or(0));
                Event::Draft(place, draft(&u.draft))
            }
            Raw::DialogPinned(u) => match u.peer {
                DialogPeer::Peer(p) => Event::Pinned(p.peer.into(), u.pinned),
                _ => return,
            },
            Raw::FolderPeers(u) => {
                for tl::enums::FolderPeer::Peer(p) in u.folder_peers {
                    ui.send(Event::Archived(p.peer.into(), p.folder_id == 1));
                }
                return;
            }
            Raw::DialogFilter(_) | Raw::DialogFilters | Raw::DialogFilterOrder(_) => {
                return load_folders(client.clone(), ui.clone(), me).await;
            }
            Raw::MessagePoll(u) => {
                let tl::enums::PollResults::Results(results) = u.results;
                Event::Poll(u.poll_id, results)
            }
            Raw::NotifySettings(u) => {
                let until = mute_until(&u.notify_settings);
                match u.peer {
                    Notify::Peer(p) => Event::Mute(p.peer.into(), until),
                    Notify::NotifyUsers => Event::DefaultMute(Scope::Users, until.unwrap_or(0)),
                    Notify::NotifyChats => Event::DefaultMute(Scope::Groups, until.unwrap_or(0)),
                    Notify::NotifyBroadcasts => {
                        Event::DefaultMute(Scope::Channels, until.unwrap_or(0))
                    }
                    _ => return,
                }
            }
            _ => return,
        },
        _ => return,
    };
    ui.send(event);
}

async fn on_message(message: &Message, ui: &Ui) {
    let peer = match message.peer_ref().await {
        Ok(Some(peer)) => peer,
        Ok(None) => return ui.error("Got a message from an unknown chat; restart to see it"),
        Err(e) => return ui.error(e),
    };
    let mut msg = to_msg(message);
    if let Some(id) = replies_to(message) {
        let snippet = match message.get_reply().await {
            Ok(Some(original)) => quoted(&original),
            Ok(None) => "Deleted message".into(),
            // It may well exist, we just couldn't get it.
            Err(_) => "Message".into(),
        };
        msg.quote = Some((id, snippet));
    }
    let chat = Chat {
        unread: !message.outgoing() as i32,
        date: message.date().as_second(),
        last: (msg.id, msg.preview()),
        ..chat(peer, message.peer())
    };
    ui.send(Event::New(chat, msg));
}

fn chat(peer_ref: PeerRef, peer: Option<&Peer>) -> Chat {
    Chat {
        peer: peer_ref,
        name: peer.map_or("Unknown".into(), name),
        scope: match (peer, peer_ref.id.kind()) {
            (Some(Peer::Channel(_)), _) => Scope::Channels,
            (_, PeerKind::Chat | PeerKind::Channel) => Scope::Groups,
            _ => Scope::Users,
        },
        pinned: false,
        unread: 0,
        date: 0,
        read_by_them: 0,
        mute_until: None,
        archived: false,
        contact: matches!(peer, Some(Peer::User(user)) if user.contact()),
        bot: matches!(peer, Some(Peer::User(user)) if user.is_bot()),
        forum: is_forum(peer),
        last: Default::default(),
        draft: String::new(),
        avatar: match peer {
            Some(Peer::User(user)) => user.photo().map(|p| p.photo_id),
            Some(Peer::Group(group)) => group.photo().map(|p| p.photo_id),
            Some(Peer::Channel(channel)) => channel.photo().map(|p| p.photo_id),
            _ => None,
        },
    }
}

fn name(peer: &Peer) -> String {
    let name = match peer {
        Peer::User(user) if user.is_self() => "Saved Messages".into(),
        Peer::User(user) => user.full_name(),
        _ => peer.name().unwrap_or_default().to_string(),
    };
    if name.is_empty() {
        "Deleted account".into()
    } else {
        name
    }
}

fn to_msg(message: &Message) -> Msg {
    let id = message.id();
    let media = message.media();
    let mut photo = None;
    let mut large = None;
    let mut poll = None;
    let mut file = None;
    let mut kind = Kind::Text;
    let tag = match &media {
        _ if message.action().is_some() => "[chat event]".into(),
        None | Some(Media::WebPage(_)) => String::new(),
        Some(Media::Photo(p)) => {
            kind = Kind::Photo;
            photo = fitting(p.thumbs(), 480.0);
            large = fitting(p.thumbs(), f32::INFINITY).map(|(picture, _)| picture);
            file = Some(format!("photo_{id}.jpg"));
            "[photo]".into()
        }
        Some(Media::Document(d)) => {
            let mime = d.mime_type().unwrap_or_default();
            let extension = mime.split('/').nth(1);
            let extension = extension.filter(|k| k.bytes().all(|b| b.is_ascii_alphanumeric()));
            let fallback = format!("file_{id}.{}", extension.unwrap_or("bin"));
            let name = safe_name(d.name().unwrap_or(&fallback));
            let megabytes = d.size().unwrap_or(0) as f64 / 1e6;
            file = Some(name.clone());
            photo = fitting(d.thumbs(), 480.0);
            if matches!(mime, "image/jpeg" | "image/png" | "image/webp") {
                large = media.clone().map(|m| Picture::File(m.into()));
            }
            if let Some(seconds) = voice_seconds(d) {
                kind = Kind::Voice(seconds);
                "Voice message".into()
            } else {
                kind = Kind::File;
                // Only for what really is one, the name shows what saving it would give.
                let gif = d.is_animated() && mime == "video/mp4";
                let what = if gif { "GIF" } else { &name };
                format!("{what} ({megabytes:.1} MB)")
            }
        }
        Some(Media::Sticker(s)) => {
            kind = Kind::Sticker;
            // Moving stickers are shown as their still picture.
            let still = s.document.mime_type() == Some("image/webp");
            photo = match s
                .document
                .resolution()
                .filter(|&(w, h)| still && w > 0 && h > 0)
            {
                Some((w, h)) => media
                    .clone()
                    .map(|m| (Picture::File(m.into()), [w as f32, h as f32])),
                None => fitting(s.document.thumbs(), 480.0),
            };
            format!("[sticker {}]", s.emoji())
        }
        Some(Media::Contact(_)) => "[contact]".into(),
        Some(Media::Poll(p)) => {
            let new = to_poll(p);
            let tag = format!("Poll: {}", new.question);
            poll = Some(new);
            tag
        }
        Some(Media::Geo(_) | Media::GeoLive(_) | Media::Venue(_)) => "[location]".into(),
        Some(_) => "[media]".into(),
    };
    let entities = message.fmt_entities().map_or(&[][..], |e| e);
    let forward = message.forward_header();
    Msg {
        id,
        topic: topic_of(message),
        kind,
        out: message.outgoing(),
        silent: message.silent(),
        sender: message
            .sender()
            .filter(|s| !message.outgoing() && s.id() != message.peer_id())
            .map(name),
        tag,
        text: message.text().to_string(),
        links: links(message.text(), entities),
        styles: markup::styles(message.text(), entities),
        source: markup::unparse(message.text(), entities),
        quote: None,
        forwarded: forward.map(|tl::enums::MessageFwdHeader::Header(h)| match h.from_name {
            Some(name) => format!("Forwarded from {name}"),
            None => "Forwarded".into(),
        }),
        photo,
        large,
        poll,
        file: media.map(Box::new).zip(file),
        reactions: match &message.raw {
            tl::enums::Message::Message(m) => m.reactions.as_ref().map_or(vec![], reactions),
            _ => vec![],
        },
        min_reactions: matches!(
            &message.raw,
            tl::enums::Message::Message(m)
                if matches!(&m.reactions, Some(tl::enums::MessageReactions::Reactions(r)) if r.min)
        ),
        time: stamp(
            &message.date().to_zoned(TimeZone::system()),
            jiff::Zoned::now().year(),
        ),
    }
}

/// When a message was sent, with the year only if it isn't this one.
fn stamp(date: &jiff::Zoned, this_year: i16) -> String {
    let format = match date.year() == this_year {
        true => "%d %b %H:%M",
        false => "%d %b %Y %H:%M",
    };
    date.strftime(format).to_string()
}

fn voice_seconds(document: &Document) -> Option<i32> {
    let Some(tl::enums::Document::Document(d)) = &document.raw.document else {
        return None;
    };
    d.attributes.iter().find_map(|a| match a {
        tl::enums::DocumentAttribute::Audio(a) if a.voice => Some(a.duration),
        _ => None,
    })
}

fn to_poll(raw: &grammers_client::media::Poll) -> Poll {
    let text =
        |tl::enums::TextWithEntities::Entities(t): &tl::enums::TextWithEntities| t.text.clone();
    let answers = raw.raw.answers.iter().filter_map(|answer| match answer {
        tl::enums::PollAnswer::Answer(a) => Some(Answer {
            text: text(&a.text),
            option: a.option.clone(),
            voters: 0,
            mine: false,
            correct: false,
        }),
        _ => None,
    });
    let mut poll = Poll {
        id: raw.raw.id,
        question: text(&raw.raw.question),
        answers: answers.collect(),
        total: 0,
        multiple: raw.raw.multiple_choice,
        quiz: raw.raw.quiz,
        closed: raw.raw.closed,
        public: raw.raw.public_voters,
        can_undo: !raw.raw.quiz && !raw.raw.revoting_disabled,
        min: raw.raw_results.min,
    };
    poll.update(&raw.raw_results);
    poll
}

/// The smallest size that is at least this wide, or else the biggest there is.
fn fitting(sizes: Vec<PhotoSize>, width: f32) -> Option<(Picture, [f32; 2])> {
    let mut sizes: Vec<_> = sizes
        .into_iter()
        .filter_map(|size| {
            let (w, h) = match &size {
                PhotoSize::Size(s) => (s.width, s.height),
                PhotoSize::Progressive(s) => (s.width, s.height),
                _ => return None,
            };
            (w > 0 && h > 0).then_some((size, [w as f32, h as f32]))
        })
        .collect();
    sizes.sort_by(|a, b| a.1[0].total_cmp(&b.1[0]));
    let sharp = sizes.iter().position(|(_, [w, _])| *w >= width);
    let index = sharp.or(sizes.len().checked_sub(1))?;
    let (size, area) = sizes.swap_remove(index);
    Some((Picture::Size(size), area))
}

fn reactions(raw: &tl::enums::MessageReactions) -> Vec<Reaction> {
    let tl::enums::MessageReactions::Reactions(raw) = raw;
    raw.results
        .iter()
        .map(|tl::enums::ReactionCount::Count(r)| Reaction {
            emoji: match &r.reaction {
                tl::enums::Reaction::Emoji(e) => e.emoticon.clone(),
                tl::enums::Reaction::Paid => "⭐".into(),
                _ => "◆".into(), // custom emoji are pictures
            },
            count: r.count,
            mine: r.chosen_order.is_some(),
        })
        .collect()
}

fn links(text: &str, entities: &[tl::enums::MessageEntity]) -> Vec<(Range<usize>, String)> {
    use tl::enums::MessageEntity as E;
    let mut links = Vec::new();
    for entity in entities {
        let (offset, length, url) = match entity {
            E::Url(e) => (e.offset, e.length, None),
            E::TextUrl(e) => (e.offset, e.length, Some(e.url.as_str())),
            _ => continue,
        };
        let range = markup::range(text, offset, length);
        if let Some(url) = web_url(url.unwrap_or(&text[range.clone()])) {
            links.push((range, url));
        }
    }
    links.sort_by_key(|(range, _)| range.start);
    links
}

/// Only ever web addresses: other schemes can start programs on this computer.
fn web_url(url: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        Some(url.into())
    } else {
        (!lower.contains("://")).then(|| format!("https://{url}"))
    }
}

/// The sender picks the name, so it must not escape the folder or pretend to be another type.
fn safe_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .filter(|c| !matches!(c, '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
        .collect();
    let clean = clean.trim().trim_end_matches(['.', ' ']);
    let (stem, extension) = match clean.rsplit_once('.') {
        Some((stem, extension)) if extension.len() <= 10 => (stem, format!(".{extension}")),
        _ => (clean, String::new()),
    };
    let stem: String = stem.chars().take(100).collect();
    let device = stem
        .split('.')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase();
    let reserved = matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (device.len() == 4 && (device.starts_with("COM") || device.starts_with("LPT")));
    let prefix = if stem.is_empty() || reserved { "_" } else { "" };
    format!("{prefix}{stem}{extension}")
}

fn free_path(dir: &Path, name: &str) -> PathBuf {
    let path = Path::new(name);
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    (1..)
        .map(|n| match n {
            1 => dir.join(name),
            n => dir.join(format!("{stem} ({n}){extension}")),
        })
        .find(|p| !p.exists())
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_token_encoding() {
        for (bytes, text) in [
            (&b""[..], ""),
            (b"f", "Zg"),
            (b"fo", "Zm8"),
            (b"foobar", "Zm9vYmFy"),
            (&[0xfb, 0xff, 0xfe], "-__-"),
        ] {
            assert_eq!(base64url(bytes), text);
        }
    }

    #[test]
    fn api_key() {
        let hash = "0123456789abcdef0123456789abcdef";
        assert_eq!(
            parse_api(&format!(" 12 : {hash}\n")),
            Some((12, hash.into()))
        );
        for bad in [
            "",
            "12",
            "12:",
            "x:0123456789abcdef0123456789abcdef",
            "12:zz",
        ] {
            assert_eq!(parse_api(bad), None);
        }
    }

    #[test]
    fn links_after_emoji() {
        let text = "👋 see example.com or here";
        let entities = [
            tl::types::MessageEntityUrl {
                offset: 7,
                length: 11,
            }
            .into(),
            tl::types::MessageEntityTextUrl {
                offset: 22,
                length: 4,
                url: "https://rust-lang.org".into(),
            }
            .into(),
        ];
        let found = links(text, &entities);
        let found: Vec<_> = found
            .iter()
            .map(|(r, u)| (&text[r.clone()], u.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                ("example.com", "https://example.com"),
                ("here", "https://rust-lang.org")
            ]
        );
        // Offsets past the end must not crash.
        let wild = tl::types::MessageEntityUrl {
            offset: 500,
            length: i32::MAX,
        }
        .into();
        links(text, &[wild]);
    }

    #[test]
    fn only_web_links_open() {
        assert_eq!(web_url("HTTPS://a.b"), Some("HTTPS://a.b".into()));
        assert_eq!(web_url("a.b/c"), Some("https://a.b/c".into()));
        for bad in ["file:///C:/x.exe", "tg://resolve?domain=x", "ms-msdt://x"] {
            assert_eq!(web_url(bad), None);
        }
    }

    #[test]
    fn hostile_file_names() {
        for (name, safe) in [
            ("report.pdf", "report.pdf"),
            ("..\\..\\evil.exe", ".._.._evil.exe"),
            ("/etc/passwd", "_etc_passwd"),
            ("photo\u{202e}gpj.exe", "photogpj.exe"),
            ("a.txt:stream", "a.txt_stream"),
            ("con.txt", "_con.txt"),
            ("..", "_"),
            ("", "_"),
        ] {
            assert_eq!(safe_name(name), safe);
        }
        assert!(safe_name(&"x".repeat(500)).len() <= 111);
    }

    #[test]
    fn pictures_survive_and_bombs_do_not() {
        let mut image = ColorImage::filled([50, 20], Color32::from_rgb(10, 200, 30));
        image[(3, 4)] = Color32::TRANSPARENT;
        let png = png(&image).unwrap();
        assert_eq!(decode(&png, LARGE).unwrap(), image);
        assert_eq!(decode(&png, 25).unwrap().resolution(), [25, 10]);
        assert!(decode(b"not a picture", LARGE).is_err());

        // Claims 60000 by 60000 pixels, over 10 GB.
        let mut bomb = png;
        for at in [16, 20] {
            bomb[at..at + 4].copy_from_slice(&60_000u32.to_be_bytes());
        }
        let mut crc = !0u32;
        for byte in &bomb[12..29] {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = crc >> 1 ^ (0xedb8_8320 * (crc & 1));
            }
        }
        bomb[29..33].copy_from_slice(&(!crc).to_be_bytes());
        let error = decode(&bomb, LARGE).unwrap_err().to_string();
        assert!(error.to_lowercase().contains("limit"), "{error}");
    }

    #[test]
    fn saving_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("feathergram-save-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(free_path(&dir, "a.txt"), dir.join("a.txt"));
        fs::write(dir.join("a.txt"), "").unwrap();
        assert_eq!(free_path(&dir, "a.txt"), dir.join("a (2).txt"));
        fs::write(dir.join("a (2).txt"), "").unwrap();
        assert_eq!(free_path(&dir, "a.txt"), dir.join("a (3).txt"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn long_pictures_go_as_files() {
        assert!(fits_photo(5000, 5000) && fits_photo(2000, 100));
        assert!(!fits_photo(5001, 5000), "too big");
        assert!(!fits_photo(2001, 100) && !fits_photo(100, 2001), "too thin");
        assert!(!fits_photo(0, 1) && !fits_photo(u32::MAX, u32::MAX));

        let path = std::env::temp_dir().join(format!("feathergram-{}.png", std::process::id()));
        let save = |size| {
            let image = ColorImage::filled(size, Color32::WHITE);
            fs::write(&path, png(&image).unwrap()).unwrap();
        };
        save([30, 20]);
        assert!(is_photo(&path));
        save([20, 900]);
        assert!(!is_photo(&path));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn times_name_other_years() {
        let date: jiff::Zoned = "2024-03-12T14:02:00+00:00[UTC]".parse().unwrap();
        assert_eq!(stamp(&date, 2024), "12 Mar 14:02");
        assert_eq!(stamp(&date, 2026), "12 Mar 2024 14:02");
    }

    #[test]
    fn only_an_ended_login_counts_as_revoked() {
        let answer = |code, name: &str| {
            InvocationError::Rpc(grammers_client::sender::RpcError {
                code,
                name: name.into(),
                value: None,
                caused_by: None,
            })
        };
        assert!(revoked(&answer(401, "SESSION_REVOKED")));
        assert!(!revoked(&answer(420, "FLOOD_WAIT")));
    }
}
