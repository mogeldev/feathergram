use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc::Sender};
use std::time::Duration;
use std::{fs, future, io, thread};

use eframe::egui::{ColorImage, Context};
use grammers_client::client::PasswordToken;
use grammers_client::media::{Media, PhotoSize};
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
use tokio::sync::mpsc::{Receiver, UnboundedReceiver, unbounded_channel};
use tokio::time::sleep;

use crate::vault::{self, Vault};

pub const PAGE: usize = 50;
const RETRY: Duration = Duration::from_secs(5);
/// Telegram recompresses photos and refuses bigger ones, those go out as files.
const MAX_PHOTO: u64 = 10_000_000;

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(PartialEq)]
pub enum Step {
    Api,
    Qr(QrCode),
    Phone,
    Code,
    Password(String),
}

/// What is in the text box: a new message, a reply or an edit.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Outgoing {
    pub text: String,
    pub files: Vec<PathBuf>,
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
        before: i32,
    },
    Read(PeerRef),
    Send(PeerRef, Outgoing),
    Delete(PeerRef, i32),
    /// `None` takes the reaction back.
    React(PeerRef, i32, Option<String>),
    SearchChat(PeerRef, String),
    FindPeople(String),
    Photo(PeerId, i32, PhotoSize),
    Save(Box<Media>, String),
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
    Open(PeerRef, String),
    Picked(PeerId, Vec<PathBuf>),
    Unread(PeerId, i32),
    ReadByThem(PeerId, i32),
    Mute(PeerId, Option<i32>),
    DefaultMute(Scope, i32),
    History {
        peer: PeerId,
        before: i32,
        page: Vec<Msg>,
    },
    HistoryFailed(PeerId, String),
    New(Chat, Msg),
    Edited(PeerId, Msg),
    Deleted(Option<PeerId>, Vec<i32>),
    /// `true` if Telegram left out which reactions are ours.
    Reactions(PeerId, i32, Vec<Reaction>, bool),
    Sent(PeerId),
    SendFailed(PeerId, Outgoing, String),
    Found(PeerId, Vec<Msg>),
    People(Vec<Chat>),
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
    pub out: bool,
    pub silent: bool,
    pub sender: Option<String>,
    /// Stands in for whatever is not text, such as "[poll]" or a file name.
    pub tag: String,
    pub text: String,
    /// Byte ranges of `text`.
    pub links: Vec<(Range<usize>, String)>,
    /// Bold and the like would be lost by editing, which only sends plain text.
    pub formatted: bool,
    pub quote: Option<String>,
    pub photo: Option<(PhotoSize, [f32; 2])>,
    /// What to download and under which name.
    pub file: Option<(Box<Media>, String)>,
    pub reactions: Vec<Reaction>,
    pub time: String,
}

impl Msg {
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

/// Runs until the user logs out.
async fn run(cmds: &mut UnboundedReceiver<Cmd>, ui: &Ui) -> Result<(), Error> {
    let dir = home()?.join(".tg-client");
    private_dir(&dir)?;
    let lock = fs::File::create(dir.join("lock"))?;
    lock.try_lock()
        .map_err(|_| "The app is already running, look for its icon next to the clock")?;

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
    let me = Peer::User(client.get_me().await?);
    handle.session.cache_peer(PeerInfo::from(&me)).await?;
    ui.send(Event::Ready);

    let mut updates = client.stream_updates(updates, Default::default()).await?;
    tokio::spawn({
        let ui = ui.clone();
        async move {
            loop {
                match updates.next().await {
                    Ok(update) => on_update(update, &ui).await,
                    Err(e) => {
                        ui.error(e);
                        sleep(RETRY).await;
                    }
                }
            }
        }
    });
    tokio::spawn(load_chats(client.clone(), ui.clone()));

    // One task sends all text, so messages arrive in the order they were typed.
    let (outbox, mut queue) = unbounded_channel::<(PeerRef, Outgoing)>();
    tokio::spawn({
        let (client, ui) = (client.clone(), ui.clone());
        async move {
            while let Some((peer, message)) = queue.recv().await {
                deliver(&client, &ui, peer, message).await;
            }
        }
    });

    while let Some(cmd) = cmds.recv().await {
        let (client, ui) = (client.clone(), ui.clone());
        match cmd {
            Cmd::Send(peer, message) if message.files.is_empty() => outbox.send((peer, message))?,
            Cmd::LogOut => match client.sign_out().await {
                Ok(_) => {
                    fs::remove_file(&login_file)?;
                    return Ok(());
                }
                Err(e) => ui.error(format!("Still logged in: {e}")),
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
        Cmd::Send(peer, message) => deliver(client, ui, peer, message).await,
        Cmd::Read(peer) => client.mark_as_read(peer).await?,
        Cmd::Load { peer, before } => ui.send(match history(client, peer, before).await {
            Ok(page) => Event::History {
                peer: peer.id,
                before,
                page,
            },
            Err(e) => Event::HistoryFailed(peer.id, e.to_string()),
        }),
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
        Cmd::SearchChat(peer, query) => {
            let mut found = client.search_messages(peer).query(&query);
            let mut page = Vec::new();
            while page.len() < PAGE
                && let Some(message) = found.next().await?
            {
                page.push(to_msg(&message));
            }
            page.reverse();
            ui.send(Event::Found(peer.id, page));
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
                    if let Some(username) = peer.username() {
                        chat.name += &format!(" @{username}");
                    }
                    people.push(chat);
                }
            }
            ui.send(Event::People(people));
        }
        Cmd::Photo(peer, id, size) => {
            let image = load_photo(client, &size).await;
            if let Err(e) = &image {
                ui.error(format!("Photo not loaded: {e}"));
            }
            ui.send(Event::Photo(peer, id, image.ok()));
        }
        Cmd::Save(media, name) => {
            let dir = home()?.join("Downloads");
            fs::create_dir_all(&dir)?;
            // Under a unique temporary name until complete, so nobody opens half a file.
            let unique = jiff::Timestamp::now().as_nanosecond();
            let part = dir.join(format!("{name}.{unique}.part"));
            let saved = client.download_media(&*media, &part).await;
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
async fn deliver(client: &Client, ui: &Ui, peer: PeerRef, mut message: Outgoing) {
    let event = match try_deliver(client, ui, peer, &mut message).await {
        Ok(()) => Event::Sent(peer.id),
        Err(e) => Event::SendFailed(peer.id, message, e.to_string()),
    };
    ui.send(event);
}

async fn try_deliver(
    client: &Client,
    ui: &Ui,
    peer: PeerRef,
    message: &mut Outgoing,
) -> Result<(), Error> {
    if let Some(id) = message.edit {
        return match client.edit_message(peer, id, message.text.as_str()).await {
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
        let mut input = InputMessage::new()
            .text(message.text.as_str())
            .reply_to(message.reply_to.as_ref().map(|(id, _)| *id));
        if let Some(path) = message.files.first() {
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
    ["jpg", "jpeg", "png"].iter().any(|e| extension == *e)
        && fs::metadata(path).is_ok_and(|m| m.len() <= MAX_PHOTO)
}

async fn refresh(client: &Client, ui: &Ui, peer: PeerRef, id: i32) -> Result<(), InvocationError> {
    if let Some(Some(message)) = client.get_messages_by_id(peer, &[id]).await?.first() {
        ui.send(Event::Edited(peer.id, to_msg(message)));
    }
    Ok(())
}

async fn load_photo(client: &Client, size: &PhotoSize) -> Result<ColorImage, Error> {
    let mut download = client.iter_download(size);
    let mut bytes = Vec::new();
    while let Some(chunk) = download.next().await? {
        bytes.extend(chunk);
        if bytes.len() as u64 > MAX_PHOTO {
            return Err("too large".into());
        }
    }
    let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg)?.to_rgb8();
    let size = [image.width() as usize, image.height() as usize];
    Ok(ColorImage::from_rgb(size, &image))
}

async fn history(client: &Client, peer: PeerRef, before: i32) -> Result<Vec<Msg>, InvocationError> {
    let mut iter = client.iter_messages(peer).offset_id(before).limit(PAGE);
    let mut messages = Vec::with_capacity(PAGE);
    while let Some(message) = iter.next().await? {
        messages.push(message);
    }
    let mut page: Vec<Msg> = messages.iter().map(to_msg).collect();

    let mut snippets: HashMap<i32, String> = page.iter().map(|m| (m.id, m.snippet())).collect();
    let mut missing: Vec<i32> = messages.iter().filter_map(replies_to).collect();
    missing.retain(|id| !snippets.contains_key(id));
    missing.sort_unstable();
    missing.dedup();
    if !missing.is_empty() {
        for message in client.get_messages_by_id(peer, &missing).await? {
            snippets.extend(message.map(|m| (m.id(), to_msg(&m).snippet())));
        }
    }
    for (msg, message) in page.iter_mut().zip(&messages) {
        msg.quote = replies_to(message).map(|id| {
            let snippet = snippets.get(&id).cloned();
            snippet.unwrap_or("Deleted message".into())
        });
    }
    Ok(page)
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

async fn on_update(update: Update, ui: &Ui) {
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
    if replies_to(message).is_some() {
        let original = message.get_reply().await.ok().flatten();
        msg.quote = Some(original.map_or("Deleted message".into(), |m| to_msg(&m).snippet()));
    }
    let chat = Chat {
        unread: !message.outgoing() as i32,
        date: message.date().as_second(),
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
    let mut file = None;
    let tag = match &media {
        _ if message.action().is_some() => "[chat event]".into(),
        None | Some(Media::WebPage(_)) => String::new(),
        Some(Media::Photo(p)) => {
            photo = preview(p.thumbs());
            file = Some(format!("photo_{id}.jpg"));
            "[photo]".into()
        }
        Some(Media::Document(d)) => {
            let kind = d.mime_type().and_then(|m| m.split('/').nth(1));
            let kind = kind.filter(|k| k.bytes().all(|b| b.is_ascii_alphanumeric()));
            let fallback = format!("file_{id}.{}", kind.unwrap_or("bin"));
            let name = safe_name(d.name().unwrap_or(&fallback));
            let megabytes = d.size().unwrap_or(0) as f64 / 1e6;
            let tag = format!("{name} ({megabytes:.1} MB)");
            file = Some(name);
            tag
        }
        Some(Media::Sticker(s)) => format!("[sticker {}]", s.emoji()),
        Some(Media::Contact(_)) => "[contact]".into(),
        Some(Media::Poll(_)) => "[poll]".into(),
        Some(Media::Geo(_) | Media::GeoLive(_) | Media::Venue(_)) => "[location]".into(),
        Some(_) => "[media]".into(),
    };
    let entities = message.fmt_entities().map_or(&[][..], |e| e);
    let (links, formatted) = links(message.text(), entities);
    Msg {
        id,
        out: message.outgoing(),
        silent: message.silent(),
        sender: message
            .sender()
            .filter(|s| !message.outgoing() && s.id() != message.peer_id())
            .map(name),
        tag,
        text: message.text().to_string(),
        links,
        formatted,
        quote: None,
        photo,
        file: media.map(Box::new).zip(file),
        reactions: match &message.raw {
            tl::enums::Message::Message(m) => m.reactions.as_ref().map_or(vec![], reactions),
            _ => vec![],
        },
        time: message
            .date()
            .to_zoned(TimeZone::system())
            .strftime("%d %b %H:%M")
            .to_string(),
    }
}

/// The smallest size that still looks sharp in a bubble.
fn preview(sizes: Vec<PhotoSize>) -> Option<(PhotoSize, [f32; 2])> {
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
    let sharp = sizes.iter().position(|(_, [w, _])| *w >= 480.0);
    let index = sharp.or(sizes.len().checked_sub(1))?;
    Some(sizes.swap_remove(index))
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

/// Web links in the text, and whether it has formatting that plain text can't express.
fn links(text: &str, entities: &[tl::enums::MessageEntity]) -> (Vec<(Range<usize>, String)>, bool) {
    use tl::enums::MessageEntity as E;
    let mut links = Vec::new();
    let mut formatted = false;
    for entity in entities {
        let (offset, length, url) = match entity {
            E::Url(e) => (e.offset, e.length, None),
            E::TextUrl(e) => {
                formatted = true;
                (e.offset, e.length, Some(e.url.as_str()))
            }
            E::Unknown(_)
            | E::Mention(_)
            | E::Hashtag(_)
            | E::BotCommand(_)
            | E::Email(_)
            | E::Phone(_)
            | E::Cashtag(_)
            | E::BankCard(_) => continue,
            _ => {
                formatted = true;
                continue;
            }
        };
        let range = utf8_index(text, offset)..utf8_index(text, offset.saturating_add(length));
        if let Some(url) = web_url(url.unwrap_or(&text[range.clone()])) {
            links.push((range, url));
        }
    }
    links.sort_by_key(|(range, _)| range.start);
    (links, formatted)
}

/// Telegram counts text in UTF-16 units.
fn utf8_index(text: &str, utf16: i32) -> usize {
    let mut units = 0;
    for (index, c) in text.char_indices() {
        if units >= utf16 {
            return index;
        }
        units += c.len_utf16() as i32;
    }
    text.len()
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
        let (found, formatted) = links(text, &entities);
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
        assert!(formatted);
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
}
