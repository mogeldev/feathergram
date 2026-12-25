use std::sync::mpsc::channel;

use eframe::egui::epaint::{ClippedShape, Shape};
use eframe::egui::{Context, Event as Input, Key, Modifiers, PointerButton, Pos2, RawInput, Rect};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::*;
use crate::backend::{Answer, Kind, Picture, Poll, Reaction};
use crate::voice::Sound;

fn msg(id: i32, text: &str) -> Msg {
    Msg {
        id,
        topic: 0,
        kind: Kind::Text,
        out: false,
        silent: false,
        sender: None,
        tag: String::new(),
        text: text.into(),
        links: vec![],
        styles: vec![],
        source: Some(text.into()),
        quote: None,
        forwarded: None,
        photo: None,
        large: None,
        poll: None,
        file: None,
        reactions: vec![],
        min_reactions: false,
        time: String::new(),
    }
}

fn user(id: i64) -> PeerRef {
    PeerId::user_unchecked(id).to_ambient_ref()
}

fn chat(id: i64, date: i64, unread: i32) -> Chat {
    Chat {
        peer: user(id),
        name: format!("chat{id}"),
        scope: Scope::Users,
        pinned: false,
        unread,
        date,
        read_by_them: 0,
        mute_until: None,
        archived: false,
        contact: false,
        bot: false,
        forum: false,
        last: (0, String::new()),
        draft: String::new(),
        avatar: None,
    }
}

fn text(text: &str) -> Outgoing {
    Outgoing {
        text: text.into(),
        ..Default::default()
    }
}

/// The app without a backend, driven by fake input.
struct Driver {
    app: App,
    cmds: UnboundedReceiver<Cmd>,
    shapes: Vec<ClippedShape>,
    /// What a screen reader is told, icons have no text to look for.
    nodes: HashMap<String, Pos2>,
    /// When the last frame wants the next one.
    repaint_in: std::time::Duration,
}

impl Driver {
    fn new() -> Self {
        let (cmd, cmds) = unbounded_channel();
        let ui = Ui(channel().0, Context::default());
        let mut app = App::new(ui, cmd, channel().1);
        app.apply(Event::Ready, true);
        Driver {
            app,
            cmds,
            shapes: vec![],
            nodes: HashMap::new(),
            repaint_in: std::time::Duration::ZERO,
        }
    }

    fn apply(&mut self, event: Event) {
        self.app.apply(event, true);
    }

    fn frame(&mut self, events: Vec<Input>) {
        let ctx = self.app.ui.1.clone();
        ctx.enable_accesskit();
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 600.0))),
            focused: true,
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| self.app.window_ui(ui));
        output.textures_delta.clear();
        self.shapes = output.shapes;
        let nodes = output.platform_output.accesskit_update.unwrap().nodes;
        self.nodes.clear();
        for (_, node) in nodes {
            if let (Some(label), Some(b)) = (node.label(), node.bounds()) {
                let center = Pos2::new((b.x0 + b.x1) as f32 / 2.0, (b.y0 + b.y1) as f32 / 2.0);
                self.nodes.insert(label.into(), center);
            }
        }
        self.repaint_in = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
    }

    fn find(&self, text: &str) -> Pos2 {
        fn search(shape: &Shape, text: &str) -> Option<Pos2> {
            match shape {
                Shape::Vec(all) => all.iter().rev().find_map(|s| search(s, text)),
                Shape::Text(t) if t.galley.text() == text => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            }
        }
        let found = self
            .shapes
            .iter()
            .rev()
            .find_map(|s| search(&s.shape, text));
        found.unwrap_or_else(|| panic!("{text:?} is not on screen"))
    }

    fn click(&mut self, text: &str) {
        self.frame(vec![]);
        self.frame(vec![]);
        self.click_at(self.find(text));
    }

    fn click_icon(&mut self, name: &str) {
        self.frame(vec![]);
        self.frame(vec![]);
        self.click_at(self.nodes[name]);
    }

    fn click_at(&mut self, pos: Pos2) {
        self.press(pos, PointerButton::Primary);
    }

    fn press(&mut self, pos: Pos2, button: PointerButton) {
        let button = |pressed| Input::PointerButton {
            pos,
            button,
            pressed,
            modifiers: Modifiers::NONE,
        };
        self.frame(vec![Input::PointerMoved(pos)]);
        self.frame(vec![button(true)]);
        self.frame(vec![button(false)]);
        self.frame(vec![]);
    }

    /// Opens a message's menu, whose button only shows under the pointer.
    fn menu(&mut self, message: &str) {
        self.frame(vec![]);
        let pos = self.find(message);
        self.frame(vec![Input::PointerMoved(pos)]);
        self.click("⋯");
    }

    fn enter(&mut self, modifiers: Modifiers) {
        self.key(Key::Enter, modifiers);
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        self.frame(vec![Input::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }]);
    }

    fn type_text(&mut self, text: &str) {
        self.frame(vec![Input::Text(text.into())]);
    }

    fn sent(&mut self) -> Vec<Cmd> {
        std::iter::from_fn(|| self.cmds.try_recv().ok()).collect()
    }

    fn with_chat(messages: Vec<Msg>) -> Self {
        let mut d = Driver::new();
        d.apply(Event::Chats(vec![chat(1, 100, 0), chat(2, 50, 0)], true));
        d.click("chat1");
        d.apply(Event::History {
            place: (user(1).id, 0),
            before: 0,
            page: messages,
        });
        d.sent();
        d
    }
}

#[test]
fn merge_pages() {
    let ids = |v: &[Msg]| v.iter().map(|m| m.id).collect::<Vec<_>>();
    let mut msgs = vec![msg(1, "old"), msg(10, "a"), msg(12, "live")];
    // A latest page keeps newer live messages and drops the part before the gap.
    merge(&mut msgs, vec![msg(11, "c"), msg(10, "b")], true);
    assert_eq!(ids(&msgs), [10, 11, 12]);
    assert_eq!(msgs[0].text, "b");
    merge(&mut msgs, vec![msg(9, "x"), msg(8, "y")], false);
    assert_eq!(ids(&msgs), [8, 9, 10, 11, 12]);
    merge(&mut msgs, vec![msg(12, "again")], false);
    assert_eq!(ids(&msgs), [8, 9, 10, 11, 12]);
    merge(&mut msgs, vec![], false);
    assert_eq!(msgs.len(), 5);
}

#[test]
fn new_messages_reorder_and_count() {
    let mut d = Driver::new();
    d.apply(Event::Chats(vec![chat(1, 100, 0), chat(2, 50, 1)], true));
    d.apply(Event::New(chat(2, 200, 1), msg(5, "hi")));
    let first = &d.app.account.chats[0];
    assert_eq!((first.name.as_str(), first.unread), ("chat2", 2));
    d.apply(Event::New(chat(3, 300, 1), msg(6, "new chat")));
    assert_eq!(d.app.account.chats[0].name, "chat3");
    d.apply(Event::Unread(user(2).id, 0));
    assert_eq!(d.app.account.chats[1].unread, 0);
}

#[test]
fn notifies_only_when_wanted() {
    let mut d = Driver::new();
    let mut toasts = |setup: &mut dyn FnMut(&mut App), new: Chat, m: Msg, focused: bool| {
        setup(&mut d.app);
        d.app.apply(Event::New(new, m), focused);
        std::mem::take(&mut d.app.account.toasts).len()
    };
    let nothing = &mut |_: &mut App| {};
    assert_eq!(
        toasts(nothing, chat(1, 1, 1), msg(1, "a"), false),
        0,
        "list not loaded"
    );
    let loaded = &mut |app: &mut App| app.apply(Event::Chats(vec![chat(1, 1, 0)], true), false);
    assert_eq!(toasts(loaded, chat(1, 2, 1), msg(2, "a"), false), 1);
    assert_eq!(
        toasts(nothing, chat(1, 2, 1), msg(3, "a"), true),
        0,
        "window in front"
    );
    assert_eq!(
        toasts(nothing, chat(1, 2, 0), msg(4, "a"), false),
        0,
        "our own"
    );
    let silent = Msg {
        silent: true,
        ..msg(5, "a")
    };
    assert_eq!(toasts(nothing, chat(1, 2, 1), silent, false), 0);
    let mute = &mut |app: &mut App| app.apply(Event::Mute(user(1).id, Some(i32::MAX)), false);
    assert_eq!(toasts(mute, chat(1, 2, 1), msg(6, "a"), false), 0);
    let expired = &mut |app: &mut App| app.apply(Event::Mute(user(1).id, Some(5)), false);
    assert_eq!(toasts(expired, chat(1, 2, 1), msg(7, "a"), false), 1);
    let default = &mut |app: &mut App| {
        app.apply(Event::Mute(user(1).id, None), false);
        app.apply(Event::DefaultMute(Scope::Users, i32::MAX), false);
    };
    assert_eq!(toasts(default, chat(1, 2, 1), msg(8, "a"), false), 0);
    // An explicit "unmuted" beats a muted default.
    let unmuted = &mut |app: &mut App| app.apply(Event::Mute(user(1).id, Some(0)), false);
    assert_eq!(toasts(unmuted, chat(1, 2, 1), msg(9, "a"), false), 1);
}

#[test]
fn nothing_typed_is_ever_lost() {
    let mut t = Thread {
        compose: text("next"),
        ..Default::default()
    };
    t.restore(text("lost?"));
    assert_eq!(t.compose, text("lost?\nnext"));

    // A failed edit comes back as an edit, the new message waits.
    let edit = Outgoing {
        edit: Some(3),
        ..text("edited")
    };
    t.restore(edit.clone());
    assert_eq!(t.compose, edit);
    // A failed message during an edit joins the waiting one.
    t.restore(text("first"));
    assert_eq!(t.compose, edit);
    t.end_edit();
    assert_eq!(t.compose, text("first\nlost?\nnext"));

    let mut t = Thread::default();
    t.restore(Outgoing {
        files: vec![Attachment::File("a.txt".into())],
        reply_to: Some((1, "q".into())),
        ..Default::default()
    });
    assert_eq!(t.compose.files.len(), 1);
    assert!(t.compose.reply_to.is_some());
}

#[test]
fn delete_only_hits_the_right_chats() {
    let mut d = Driver::new();
    let (user, channel) = (user(1).id, PeerId::channel_unchecked(1));
    for peer in [user, channel] {
        d.app.account.threads.entry((peer, 0)).or_default().msgs = vec![msg(7, "x")];
    }
    let count = |d: &Driver, peer| d.app.account.threads[&(peer, 0)].msgs.len();
    d.apply(Event::Deleted(None, vec![7]));
    assert_eq!((count(&d, user), count(&d, channel)), (0, 1));
    d.apply(Event::Deleted(Some(channel), vec![7]));
    assert_eq!(count(&d, channel), 0);
}

#[test]
fn updates_keep_what_telegram_left_out() {
    let mut d = Driver::with_chat(vec![Msg {
        quote: Some((9, "quoted".into())),
        reactions: vec![Reaction {
            emoji: "🔥".into(),
            count: 1,
            mine: true,
        }],
        ..msg(1, "a")
    }]);
    let new = vec![Reaction {
        emoji: "🔥".into(),
        count: 2,
        mine: false,
    }];
    d.apply(Event::Reactions(user(1).id, 1, new.clone(), true));
    let shown = |d: &Driver| d.app.account.threads[&(user(1).id, 0)].msgs[0].clone();
    assert!(shown(&d).reactions[0].mine);
    d.apply(Event::Reactions(user(1).id, 1, new, false));
    assert!(!shown(&d).reactions[0].mine);
    d.apply(Event::Edited(user(1).id, msg(1, "b")));
    assert_eq!(
        (shown(&d).text.as_str(), shown(&d).quote),
        ("b", Some((9, "quoted".into())))
    );
}

#[test]
fn open_type_and_send() {
    let mut d = Driver::new();
    d.apply(Event::Chats(vec![chat(1, 100, 3)], true));
    d.frame(vec![]);
    d.find("3");
    d.click("chat1");
    let sent = d.sent();
    assert!(matches!(
        sent[..],
        [Cmd::Load { before: 0, .. }, Cmd::Read(_, 0, _)]
    ));
    d.enter(Modifiers::NONE);
    assert!(d.sent().is_empty(), "empty message");
    d.type_text("a");
    d.enter(Modifiers::SHIFT);
    d.type_text("b");
    assert!(d.sent().is_empty());
    d.enter(Modifiers::NONE);
    assert!(matches!(&d.sent()[..], [Cmd::Send(_, 0, m)] if *m == text("a\nb")));

    d.frame(vec![]);
    d.type_text("more");
    d.apply(Event::Picked((user(1).id, 0), vec!["a.txt".into()]));
    d.click_icon("Send (Enter)");
    let expected = Outgoing {
        files: vec![Attachment::File("a.txt".into())],
        ..text("more")
    };
    assert!(matches!(&d.sent()[..], [Cmd::Send(_, 0, m)] if *m == expected));
}

#[test]
fn reply_edit_react_and_delete() {
    let own = Msg {
        out: true,
        ..msg(8, "mine")
    };
    let mut d = Driver::with_chat(vec![own.clone()]);
    d.type_text("draft");
    d.menu("mine");
    d.click("Edit");
    d.frame(vec![]);
    d.type_text("!");
    d.enter(Modifiers::NONE);
    assert!(
        matches!(&d.sent()[..], [Cmd::Send(_, 0, m)] if m.edit == Some(8) && m.text.len() == 5)
    );
    let compose = |d: &Driver| d.app.account.threads[&(user(1).id, 0)].compose.clone();
    assert_eq!(compose(&d), text("draft"), "the draft survives an edit");

    d.menu("mine");
    d.click("Reply");
    d.frame(vec![]);
    d.enter(Modifiers::NONE);
    let sent = d.sent();
    assert!(matches!(&sent[..], [Cmd::Send(_, 0, m)] if m.reply_to == Some((8, "mine".into()))));

    d.menu("mine");
    d.click("🔥");
    assert!(matches!(&d.sent()[..], [Cmd::React(_, 8, Some(e))] if e == "🔥"));

    d.menu("mine");
    d.click("Delete");
    assert!(d.sent().is_empty(), "asks first");
    d.frame(vec![]);
    d.find("Delete this message for everyone?");
    d.click("Cancel");
    assert!(d.sent().is_empty());
    d.menu("mine");
    d.click("Delete");
    d.click("Delete");
    assert!(matches!(d.sent()[..], [Cmd::Delete(_, 8)]));
}

#[test]
fn search_people_and_messages() {
    let mut d = Driver::with_chat(vec![msg(1, "hello")]);
    d.key(Key::K, Modifiers::COMMAND);
    d.type_text("CHAT2");
    d.frame(vec![]);
    d.find("chat2");
    d.enter(Modifiers::NONE);
    assert!(matches!(&d.sent()[..], [Cmd::FindPeople(q)] if q == "CHAT2"));
    let found = Chat {
        last: (0, "@new".into()),
        ..chat(9, 0, 0)
    };
    d.apply(Event::People("CHAT2".into(), vec![found]));
    d.click("chat9");
    assert!(matches!(&d.sent()[..], [Cmd::Load { peer, .. }] if *peer == user(9)));

    d.frame(vec![]);
    d.find("chat1");
    d.key(Key::K, Modifiers::COMMAND);
    d.type_text("nobody");
    d.key(Key::Escape, Modifiers::NONE);
    assert!(d.app.account.filter.is_empty(), "all chats are back");

    d.click_icon("Search in this chat (Ctrl+F)");
    assert!(
        d.find("Search in this chat").y < 30.0,
        "the header is a slim bar"
    );
    d.type_text("word");
    d.enter(Modifiers::NONE);
    assert!(matches!(&d.sent()[..], [Cmd::SearchChat(p, 0, q)] if *p == user(9) && q == "word"));
    d.apply(Event::Found((user(1).id, 0), vec![msg(1, "wrong chat")]));
    assert!(d.app.account.results.is_none());
    d.apply(Event::Found((user(9).id, 0), vec![msg(4, "a word")]));
    d.frame(vec![]);
    d.find("a word");
    d.click("Close search");
    assert!(d.app.account.results.is_none());
    d.key(Key::F, Modifiers::COMMAND);
    d.type_text("typed right away");
    assert_eq!(d.app.account.query, "typed right away");
    d.key(Key::Escape, Modifiers::NONE);
    assert!(!d.app.account.searching);
}

#[test]
fn links_open_and_logout_forgets_everything() {
    let link = Msg {
        links: vec![(0..7, "https://a.b/real".into())],
        ..msg(1, "a.b/xyz")
    };
    let mut d = Driver::with_chat(vec![link]);
    d.menu("a.b/xyz");
    d.frame(vec![]);
    d.find("Open https://a.b/real");
    d.click_icon("Menu");
    d.click("Log out");
    assert!(d.sent().is_empty(), "asks first");
    d.click("Log out");
    assert!(matches!(d.sent()[..], [Cmd::LogOut]));
    d.apply(Event::LoggedOut);
    assert!(d.app.account.chats.is_empty() && d.app.account.threads.is_empty());
}

#[test]
fn idle_costs_nothing() {
    let link = Msg {
        links: vec![(0..7, "https://a.b/real".into())],
        reactions: vec![Reaction {
            emoji: "🔥".into(),
            count: 1,
            mine: true,
        }],
        ..msg(1, "a.b/xyz")
    };
    let mut d = Driver::with_chat(vec![link]);
    for _ in 0..100 {
        d.frame(vec![]);
    }
    // Waiting for the next cursor blink is fine, redrawing non-stop is not.
    for _ in 0..100 {
        d.frame(vec![]);
        assert!(!d.repaint_in.is_zero());
    }
}

#[test]
fn one_time_below_messages_sent_together() {
    let at = |id, time: &str| Msg {
        time: time.into(),
        ..msg(id, &format!("text{id}"))
    };
    let mut d = Driver::with_chat(vec![at(1, "09:38"), at(2, "09:38"), at(3, "09:41")]);
    d.frame(vec![]);
    d.frame(vec![]);
    let times = d
        .shapes
        .iter()
        .filter(|s| matches!(&s.shape, Shape::Text(t) if t.galley.text() == "09:38"));
    assert_eq!(times.count(), 1);
    assert!((d.find("text2").y..d.find("text3").y).contains(&d.find("09:38").y));
}

fn compose(d: &Driver) -> Outgoing {
    d.app.account.threads[&(user(1).id, 0)].compose.clone()
}

fn photo(id: i32) -> Msg {
    let size = grammers_client::tl::types::PhotoSize {
        r#type: "x".into(),
        w: 300,
        h: 200,
        size: 9,
    };
    let photo = grammers_client::tl::types::Photo {
        has_stickers: false,
        id: 1,
        access_hash: 1,
        file_reference: vec![],
        date: 0,
        sizes: vec![size.into()],
        video_sizes: None,
        dc_id: 2,
    };
    let sizes = grammers_client::media::Photo::from_raw(photo.into()).thumbs();
    let picture = Picture::Size(sizes.into_iter().next().unwrap());
    Msg {
        kind: Kind::Photo,
        tag: "[photo]".into(),
        photo: Some((picture.clone(), [300.0, 200.0])),
        large: Some(picture),
        ..msg(id, "")
    }
}

#[test]
fn folders_and_archive_sort_the_list() {
    let muted = Chat {
        mute_until: Some(i32::MAX),
        contact: true,
        ..chat(1, 5, 1)
    };
    let archived = Chat {
        archived: true,
        ..chat(2, 4, 0)
    };
    let group = Chat {
        scope: Scope::Groups,
        ..chat(3, 3, 0)
    };
    let folder = Folder {
        name: "Work".into(),
        contacts: true,
        groups: true,
        no_read: true,
        exclude: vec![],
        include: vec![archived.peer.id],
        ..Default::default()
    };
    assert!(folder.contains(&muted, true), "unread contact");
    assert!(folder.contains(&archived, false), "added by hand");
    assert!(!folder.contains(&group, false), "nothing unread");
    let quiet = Folder {
        contacts: true,
        no_muted: true,
        ..Default::default()
    };
    assert!(!quiet.contains(&muted, true) && quiet.contains(&muted, false));
    let without = Folder {
        contacts: true,
        include: vec![muted.peer.id],
        exclude: vec![muted.peer.id],
        ..Default::default()
    };
    assert!(!without.contains(&muted, false));

    let mut d = Driver::new();
    d.apply(Event::Chats(vec![muted, archived, group], true));
    d.apply(Event::Folders(vec![folder]));
    let shown = |d: &mut Driver| {
        d.frame(vec![]);
        d.frame(vec![]);
        let names = ["chat1", "chat2", "chat3"];
        names.map(|name| d.nodes.keys().any(|k| k.starts_with(name)))
    };
    assert_eq!(shown(&mut d), [true, false, true]);
    d.click("Work");
    assert_eq!(shown(&mut d), [true, true, false]);
    d.click("Archive");
    assert_eq!(shown(&mut d), [false, true, false]);
    // Without anything in it there is no archive to be in.
    d.apply(Event::Archived(user(2).id, false));
    assert_eq!(shown(&mut d), [true, true, true]);
}

#[test]
fn right_click_mutes_pins_and_archives() {
    for (label, check) in [
        (
            "Mute",
            (|c| matches!(c, Cmd::Mute(_, true))) as fn(&Cmd) -> bool,
        ),
        ("Pin", |c| matches!(c, Cmd::Pin(_, true))),
        ("Archive", |c| matches!(c, Cmd::Archive(_, true))),
    ] {
        let mut d = Driver::new();
        d.apply(Event::Chats(vec![chat(1, 1, 0), chat(2, 2, 0)], true));
        d.frame(vec![]);
        d.frame(vec![]);
        d.press(d.find("chat1"), PointerButton::Secondary);
        d.click(label);
        let sent = d.sent();
        assert!(sent.len() == 1 && check(&sent[0]), "{label}");
    }
    let mut d = Driver::new();
    d.apply(Event::Chats(vec![chat(1, 1, 0), chat(2, 2, 0)], true));
    d.apply(Event::Pinned(user(1).id, true));
    assert_eq!(d.app.account.chats[0].name, "chat1");
}

#[test]
fn the_list_shows_the_last_message() {
    let mut d = Driver::with_chat(vec![msg(1, "first")]);
    let new = Chat {
        last: (2, "second".into()),
        ..chat(1, 200, 1)
    };
    d.apply(Event::New(new, msg(2, "second")));
    let last = |d: &Driver| d.app.account.chats[0].last.1.clone();
    assert_eq!(last(&d), "second");
    d.apply(Event::Edited(user(1).id, msg(2, "changed")));
    assert_eq!(last(&d), "changed");
    d.apply(Event::Deleted(None, vec![2]));
    assert_eq!(last(&d), "first");
    d.apply(Event::Deleted(None, vec![1]));
    assert_eq!(last(&d), "Deleted message");
}

#[test]
fn drafts_travel_between_devices() {
    let mut d = Driver::with_chat(vec![]);
    let place = (user(1).id, 0);
    let ctx = d.app.ui.1.clone();
    let pause = |d: &mut Driver| {
        let thread = d.app.account.threads.get_mut(&place).unwrap();
        if let Some((since, _)) = &mut thread.typed {
            *since -= PAUSE;
        }
        d.app.tick(&ctx);
        d.sent()
    };
    d.type_text("half a");
    d.app.tick(&d.app.ui.1.clone());
    assert!(d.sent().is_empty(), "still typing");
    assert!(matches!(&pause(&mut d)[..], [Cmd::Draft(_, 0, t)] if t == "half a"));
    assert!(pause(&mut d).is_empty(), "only once");

    d.apply(Event::Draft(place, "half a sentence".into()));
    assert_eq!(compose(&d).text, "half a sentence");
    assert!(pause(&mut d).is_empty(), "must not echo");
    d.type_text("!");
    d.apply(Event::Draft(place, "from the phone".into()));
    assert!(compose(&d).text.contains('!'), "what is typed here wins");
    assert_eq!(pause(&mut d).len(), 1);

    d.enter(Modifiers::NONE);
    assert!(matches!(&d.sent()[..], [Cmd::Send(..)]));
    assert!(pause(&mut d).is_empty(), "sending deletes it already");
    // Editing an old message is no draft, and one that arrives meanwhile waits.
    let own = Msg {
        out: true,
        ..msg(8, "mine")
    };
    d.apply(Event::New(chat(1, 300, 0), own));
    d.menu("mine");
    d.click("Edit");
    d.type_text("?");
    assert!(pause(&mut d).is_empty());
    d.apply(Event::Draft(place, "later".into()));
    assert!(compose(&d).edit.is_some());
    d.app.account.threads.get_mut(&place).unwrap().end_edit();
    assert_eq!(compose(&d), text("later"));

    let waiting = Chat {
        draft: "unsent".into(),
        ..chat(2, 50, 0)
    };
    d.apply(Event::Chats(vec![waiting], true));
    d.frame(vec![]);
    d.frame(vec![]);
    d.find("Draft: unsent");
}

#[test]
fn quotes_lead_to_the_original() {
    let reply = |id, to: i32| Msg {
        quote: Some((to, format!("quote{to}"))),
        ..msg(id, &format!("reply{id}"))
    };
    let mut page: Vec<Msg> = (10..60).map(|id| msg(id, &format!("text{id}"))).collect();
    page.extend([reply(60, 11), reply(61, 3)]);
    let mut d = Driver::with_chat(page);
    d.frame(vec![]);
    d.frame(vec![]);
    d.click("» quote11");
    d.frame(vec![]);
    d.frame(vec![]);
    let y = d.find("text11").y;
    assert!(
        (0.0..600.0).contains(&y),
        "scrolled to it, but it is at {y}"
    );
    assert!(d.sent().is_empty());

    // An older one has to be fetched first.
    let thread = d.app.account.threads.get_mut(&(user(1).id, 0)).unwrap();
    thread.msgs = vec![reply(61, 3)];
    d.click("» quote3");
    assert!(matches!(d.sent()[..], [Cmd::Around(_, 0, 3)]));
    let around = (1..50).map(|id| msg(id, &format!("old{id}"))).collect();
    d.apply(Event::Around((user(1).id, 0), 3, around));
    d.frame(vec![]);
    d.frame(vec![]);
    let y = d.find("old3").y;
    assert!((0.0..600.0).contains(&y), "{y}");
    d.click("Back to the newest messages");
    d.frame(vec![]);
    d.find("reply61");
}

#[test]
fn search_results_lead_into_the_chat() {
    let mut d = Driver::with_chat(vec![msg(100, "now")]);
    d.key(Key::F, Modifiers::COMMAND);
    d.apply(Event::Found((user(1).id, 0), vec![msg(5, "found")]));
    d.click("Show in chat");
    assert!(matches!(d.sent()[..], [Cmd::Around(_, 0, 5)]));
}

#[test]
fn forward_to_a_chat() {
    let mut d = Driver::with_chat(vec![msg(7, "hello")]);
    d.menu("hello");
    d.click("Forward");
    d.frame(vec![]);
    d.type_text("chat2");
    d.click("Forward to");
    // Also in the list behind the window, the last one is on top.
    d.click("chat2");
    let sent = d.sent();
    assert!(
        matches!(&sent[..], [Cmd::Forward { from, id: 7, to, .. }] if *from == user(1) && *to == user(2))
    );
    assert!(d.app.account.forward.is_none());
}

#[test]
fn formatting_can_be_typed_and_edited() {
    let mut d = Driver::with_chat(vec![Msg {
        out: true,
        source: Some("a **b**".into()),
        ..msg(1, "a b")
    }]);
    d.type_text("word");
    d.key(Key::A, Modifiers::COMMAND);
    d.key(Key::B, Modifiers::COMMAND);
    assert_eq!(compose(&d).text, "**word**");
    d.key(Key::B, Modifiers::COMMAND);
    d.key(Key::I, Modifiers::COMMAND);
    assert_eq!(compose(&d).text, "__word__");
    d.menu("a b");
    d.click("Edit");
    assert_eq!(compose(&d).text, "a **b**");

    // Formatting there is no sign for would be lost.
    let mut d = Driver::with_chat(vec![Msg {
        out: true,
        source: None,
        ..msg(1, "secret")
    }]);
    d.menu("secret");
    d.click("Edit");
    assert_eq!(compose(&d).edit, None);
}

#[test]
fn a_pasted_picture_is_attached() {
    let mut d = Driver::with_chat(vec![]);
    d.frame(vec![]);
    let image = egui::ColorImage::filled([4, 3], Color32::RED);
    d.frame(vec![Input::PasteImage(image.into())]);
    d.frame(vec![]);
    d.find("Picture, 4 × 3");
    d.enter(Modifiers::NONE);
    let sent = d.sent();
    assert!(
        matches!(&sent[..], [Cmd::Send(_, 0, m)] if matches!(m.files[..], [Attachment::Picture(_)]))
    );
}

#[test]
fn pictures_open_large() {
    let mut d = Driver::with_chat(vec![photo(4)]);
    d.frame(vec![]);
    d.sent();
    d.click_icon("[photo]");
    assert!(matches!(d.sent()[..], [Cmd::View(_, 4, _)]));
    let image = || egui::ColorImage::filled([40, 30], Color32::RED);
    d.apply(Event::View(9, Some(image())));
    assert!(
        matches!(d.app.account.viewer, Some((4, None))),
        "another one"
    );
    d.apply(Event::View(4, Some(image())));
    d.frame(vec![]);
    assert!(matches!(d.app.account.viewer, Some((4, Some(_)))));
    d.key(Key::Escape, Modifiers::NONE);
    d.frame(vec![]);
    assert!(d.app.account.viewer.is_none());
}

#[test]
fn polls() {
    let answer = |text: &str| Answer {
        text: text.into(),
        option: text.into(),
        voters: 0,
        mine: false,
        correct: false,
    };
    let poll = Poll {
        id: 77,
        question: "Pizza?".into(),
        answers: vec![answer("yes"), answer("no")],
        total: 0,
        multiple: false,
        quiz: false,
        closed: false,
        public: false,
        can_undo: true,
        min: false,
    };
    let with = |poll: &Poll| {
        Driver::with_chat(vec![Msg {
            poll: Some(poll.clone()),
            ..msg(1, "")
        }])
    };
    let mut d = with(&poll);
    d.click("yes");
    assert!(matches!(&d.sent()[..], [Cmd::Vote(_, 1, o)] if *o == [b"yes".to_vec()]));

    let results = |min, mine| grammers_client::tl::types::PollResults {
        min,
        has_unread_votes: false,
        can_view_stats: false,
        results: Some(vec![
            grammers_client::tl::types::PollAnswerVoters {
                chosen: mine,
                correct: false,
                option: b"yes".to_vec(),
                voters: Some(3),
                recent_voters: None,
            }
            .into(),
        ]),
        total_voters: Some(4),
        recent_voters: None,
        solution: None,
        solution_entities: None,
        solution_media: None,
    };
    d.apply(Event::Poll(77, results(false, true).into()));
    // The one for everybody doesn't know what we chose.
    d.apply(Event::Poll(77, results(true, false).into()));
    d.frame(vec![]);
    d.find("yes (75%, your vote)");
    d.click("Take back my vote");
    assert!(matches!(&d.sent()[..], [Cmd::Vote(_, 1, o)] if o.is_empty()));

    let mut d = with(&Poll {
        multiple: true,
        ..poll
    });
    d.click("yes");
    d.click("no");
    assert!(d.sent().is_empty());
    d.click("Vote");
    assert!(matches!(&d.sent()[..], [Cmd::Vote(_, 1, o)] if o.len() == 2));
}

#[test]
fn forums_have_topics() {
    let forum = PeerId::channel_unchecked(5).to_ambient_ref();
    let as_forum = |unread, last: &str| Chat {
        peer: forum,
        name: "Forum".into(),
        scope: Scope::Groups,
        forum: true,
        last: (1, last.into()),
        ..chat(5, 100, unread)
    };
    let topic = |id, name: &str| Topic {
        id,
        name: name.into(),
        pinned: false,
        unread: 0,
        date: 1,
        last: String::new(),
        draft: String::new(),
    };
    let mut d = Driver::new();
    d.apply(Event::Chats(vec![as_forum(0, "")], true));
    d.click("Forum");
    assert!(matches!(d.sent()[..], [Cmd::Topics(p)] if p == forum));
    d.apply(Event::Topics(
        forum.id,
        vec![topic(1, "General"), topic(40, "Rust")],
    ));
    d.click("Rust");
    let sent = d.sent();
    assert!(matches!(
        sent[..],
        [Cmd::Load { topic: 40, .. }, Cmd::Topics(_)]
    ));
    let in_topic = |id, topic, text: &str| Msg {
        topic,
        ..msg(id, text)
    };
    let place = (forum.id, 40);
    d.apply(Event::History {
        place,
        before: 0,
        page: vec![in_topic(50, 40, "in rust")],
    });
    d.frame(vec![]);
    d.sent();
    d.apply(Event::New(as_forum(1, "x"), in_topic(51, 1, "in general")));
    assert_eq!(d.app.account.threads[&place].msgs.len(), 1, "another topic");
    assert_eq!(d.app.account.topic(forum.id, 1).unwrap().unread, 1);
    d.apply(Event::New(as_forum(1, "y"), in_topic(52, 40, "also rust")));
    d.frame(vec![]);
    assert!(matches!(d.sent()[..], [Cmd::Read(_, 40, 52)]));
    assert_eq!(
        d.app.account.chats[0].unread, 1,
        "the other topic is still unread"
    );
    d.type_text("hi");
    d.enter(Modifiers::NONE);
    assert!(matches!(&d.sent()[..], [Cmd::Send(_, 40, m)] if m.text == "hi"));
    d.frame(vec![]);
    d.key(Key::F, Modifiers::COMMAND);
    d.type_text("hit");
    d.enter(Modifiers::NONE);
    assert!(matches!(&d.sent()[..], [Cmd::SearchChat(_, 40, q)] if q == "hit"));
    // The answer for a topic that was left is of no use.
    d.apply(Event::Found((forum.id, 1), vec![in_topic(7, 1, "hit")]));
    assert!(d.app.account.results.is_none());
    d.apply(Event::Around((forum.id, 1), 7, vec![in_topic(7, 1, "hit")]));
    assert!(d.app.account.results.is_none());
    d.apply(Event::Found(place, vec![in_topic(8, 40, "hit too")]));
    assert_eq!(d.app.account.results.as_ref().unwrap().len(), 1);
    d.app.account.stop_searching();
    d.click_icon("All topics");
    d.frame(vec![]);
    d.find("General");
}

#[test]
fn group_info_and_members() {
    let mut d = Driver::with_chat(vec![]);
    d.click("chat1");
    assert!(matches!(d.sent()[..], [Cmd::Info(p)] if p == user(1)));
    d.apply(Event::Info(
        user(1).id,
        Info {
            about: "All about us".into(),
            facts: vec!["2 members".into()],
            members: vec![chat(8, 0, 0), chat(9, 0, 0)],
        },
    ));
    d.frame(vec![]);
    d.frame(vec![]);
    d.find("All about us");
    d.click("chat9");
    assert!(matches!(d.sent()[..], [Cmd::Load { peer, .. }] if peer == user(9)));
    assert!(d.app.account.info.is_none());
}

#[test]
fn voice_messages_play_and_stop() {
    let media = grammers_client::media::Media::from_raw(
        grammers_client::tl::types::MessageMediaDice {
            value: 1,
            emoticon: String::new(),
            game_outcome: None,
        }
        .into(),
    );
    let mut d = Driver::with_chat(vec![Msg {
        kind: Kind::Voice(75),
        file: Some((media.unwrap().into(), "voice.ogg".into())),
        ..msg(1, "")
    }]);
    // Silent, whatever length it claims.
    let sound = |seconds| {
        let mut sound = Sound::new(&[], 1);
        sound.seconds = seconds;
        Ok(sound)
    };
    d.click("Play voice message (1:15)");
    assert!(matches!(d.sent()[..], [Cmd::Voice(_, 1, _)]));
    d.apply(Event::Voice(2, sound(9.0)));
    assert!(
        matches!(d.app.account.voice, Some((1, None))),
        "another one"
    );
    d.apply(Event::Voice(1, sound(75.0)));
    d.click("Stop (0:00 of 1:15)");
    assert!(d.app.account.voice.is_none());
    // Too late, it was stopped.
    d.apply(Event::Voice(1, sound(75.0)));
    assert!(d.app.account.voice.is_none());
    d.click("Play voice message (1:15)");
    d.apply(Event::Voice(1, sound(0.0)));
    d.app.tick(&d.app.ui.1.clone());
    assert!(d.app.account.voice.is_none(), "over");
}

#[test]
fn profile_pictures_load_once() {
    let with = Chat {
        avatar: Some(3),
        ..chat(1, 1, 0)
    };
    let mut d = Driver::new();
    d.apply(Event::Chats(vec![with, chat(2, 2, 0)], true));
    d.frame(vec![]);
    d.frame(vec![]);
    d.frame(vec![]);
    assert!(matches!(d.sent()[..], [Cmd::Avatar(p, 3)] if p == user(1)));
}

#[test]
fn old_messages_on_screen_mark_nothing_read() {
    let mut d = Driver::with_chat(vec![msg(100, "now")]);
    d.apply(Event::Around((user(1).id, 0), 3, vec![msg(3, "long ago")]));
    d.apply(Event::New(chat(1, 200, 1), msg(101, "unseen")));
    d.frame(vec![]);
    d.frame(vec![]);
    assert!(d.sent().is_empty());
    assert_eq!(d.app.account.chat(user(1).id).unwrap().unread, 1);
    d.click("Back to the newest messages");
    d.frame(vec![]);
    assert!(matches!(d.sent()[..], [Cmd::Read(_, 0, _)]));
}

/// A frame in which the window was asked to close. `true` if the app kept it open.
fn close(d: &mut Driver) -> bool {
    let ctx = d.app.ui.1.clone();
    let mut input = RawInput::default();
    let window = input.viewports.entry(egui::ViewportId::ROOT).or_default();
    window.events.push(egui::ViewportEvent::Close);
    // As eframe does it, the logic first and then the window.
    let mut output = ctx.run_ui(input, |ui| {
        d.app.ask_before_closing(ui.ctx());
        d.app.window_ui(ui);
    });
    output.textures_delta.clear();
    output.viewport_output[&egui::ViewportId::ROOT]
        .commands
        .contains(&egui::ViewportCommand::CancelClose)
}

#[test]
fn closing_while_sending_asks_first() {
    let mut d = Driver::with_chat(vec![]);
    assert!(!close(&mut d), "nothing to lose");
    d.type_text("on its way");
    d.enter(Modifiers::NONE);
    assert!(close(&mut d));
    d.click("Cancel");
    assert!(d.app.confirm.is_none() && !d.app.quit_anyway);
    // Logging out would drop it just the same.
    d.click_icon("Menu");
    d.click("Log out");
    d.find("Messages are still being sent and would be lost. Log out anyway?");
    d.click("Cancel");
    assert!(close(&mut d), "asks again");
    d.click("Quit");
    assert!(!close(&mut d), "told and confirmed");
}

#[test]
fn a_new_person_keeps_their_name() {
    let mut d = Driver::new();
    d.app.open_chat(user(9), "New Person".into(), None);
    // What comes back for a first private message has no names.
    let nameless = Chat {
        name: "Unknown".into(),
        ..chat(9, 100, 0)
    };
    d.apply(Event::New(nameless, msg(1, "hi")));
    assert_eq!(d.app.account.chats[0].name, "New Person");
}

#[test]
fn chats_that_are_not_open_keep_one_page() {
    let many = (1..=200).map(|id| msg(id, "x")).collect();
    let mut d = Driver::with_chat(many);
    let place = (user(1).id, 0);
    d.apply(Event::New(chat(1, 200, 0), msg(201, "still open")));
    assert_eq!(d.app.account.threads[&place].msgs.len(), 201);
    d.app.open_chat(user(2), "chat2".into(), None);
    for id in 202..300 {
        d.apply(Event::New(chat(1, 300, 1), msg(id, "y")));
    }
    let thread = &d.app.account.threads[&place];
    assert_eq!(thread.msgs.len(), PAGE);
    assert_eq!(thread.msgs.last().unwrap().id, 299);
    assert!(!thread.complete, "the older ones can be loaded again");
}

#[test]
fn late_answers_are_dropped() {
    let mut d = Driver::with_chat(vec![msg(1, "hello")]);
    d.key(Key::F, Modifiers::COMMAND);
    d.key(Key::Escape, Modifiers::NONE);
    d.apply(Event::Found((user(1).id, 0), vec![msg(5, "old hit")]));
    assert!(d.app.account.results.is_none());
    d.apply(Event::People("gone".into(), vec![chat(9, 0, 0)]));
    assert!(d.app.account.people.is_empty());
}

#[test]
fn edits_keep_our_marks() {
    let answer = |mine| Answer {
        text: "yes".into(),
        option: b"yes".to_vec(),
        voters: 1,
        mine,
        correct: false,
    };
    let marked = |mine, min| Msg {
        reactions: vec![Reaction {
            emoji: "🔥".into(),
            count: 1,
            mine,
        }],
        min_reactions: min,
        poll: Some(Poll {
            id: 1,
            question: "Pizza?".into(),
            answers: vec![answer(mine)],
            total: 1,
            multiple: false,
            quiz: false,
            closed: false,
            public: false,
            can_undo: true,
            min,
        }),
        ..msg(1, "edited")
    };
    let mut d = Driver::with_chat(vec![marked(true, false)]);
    let mine = |d: &Driver| {
        let msg = &d.app.account.threads[&(user(1).id, 0)].msgs[0];
        let poll = msg.poll.as_ref().unwrap();
        (msg.reactions[0].mine, poll.answers[0].mine)
    };
    // A copy made for everybody.
    d.apply(Event::Edited(user(1).id, marked(false, true)));
    assert_eq!(mine(&d), (true, true));
    // One that knows we took both back.
    d.apply(Event::Edited(user(1).id, marked(false, false)));
    assert_eq!(mine(&d), (false, false));
}

#[test]
fn the_chosen_folder_stays_when_reordered() {
    let folder = |id, name: &str| Folder {
        id,
        name: name.into(),
        ..Default::default()
    };
    let mut d = Driver::new();
    d.apply(Event::Folders(vec![folder(2, "Work"), folder(3, "Home")]));
    d.app.account.tab = Tab::Folder(1);
    d.apply(Event::Folders(vec![folder(3, "Home"), folder(2, "Work")]));
    assert!(d.app.account.tab == Tab::Folder(0));
    d.apply(Event::Folders(vec![folder(2, "Work")]));
    assert!(d.app.account.tab == Tab::All, "it was deleted");
}
