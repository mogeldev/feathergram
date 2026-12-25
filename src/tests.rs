use std::sync::mpsc::channel;

use eframe::egui::epaint::{ClippedShape, Shape};
use eframe::egui::{Context, Event as Input, Key, Modifiers, PointerButton, Pos2, RawInput, Rect};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::*;
use crate::backend::Reaction;

fn msg(id: i32, text: &str) -> Msg {
    Msg {
        id,
        out: false,
        silent: false,
        sender: None,
        tag: String::new(),
        text: text.into(),
        links: vec![],
        formatted: false,
        quote: None,
        photo: None,
        file: None,
        reactions: vec![],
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
        let button = |pressed| Input::PointerButton {
            pos,
            button: PointerButton::Primary,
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
        d.key(Key::K, Modifiers::COMMAND);
        d.click("chat1");
        d.apply(Event::History {
            peer: user(1).id,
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
        files: vec!["a.txt".into()],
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
        d.app.account.threads.entry(peer).or_default().msgs = vec![msg(7, "x")];
    }
    let count = |d: &Driver, peer| d.app.account.threads[&peer].msgs.len();
    d.apply(Event::Deleted(None, vec![7]));
    assert_eq!((count(&d, user), count(&d, channel)), (0, 1));
    d.apply(Event::Deleted(Some(channel), vec![7]));
    assert_eq!(count(&d, channel), 0);
}

#[test]
fn updates_keep_what_telegram_left_out() {
    let mut d = Driver::with_chat(vec![Msg {
        quote: Some("quoted".into()),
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
    let shown = |d: &Driver| d.app.account.threads[&user(1).id].msgs[0].clone();
    assert!(shown(&d).reactions[0].mine);
    d.apply(Event::Reactions(user(1).id, 1, new, false));
    assert!(!shown(&d).reactions[0].mine);
    d.apply(Event::Edited(user(1).id, msg(1, "b")));
    assert_eq!(
        (shown(&d).text.as_str(), shown(&d).quote.as_deref()),
        ("b", Some("quoted"))
    );
}

#[test]
fn open_type_and_send() {
    let mut d = Driver::new();
    d.apply(Event::Chats(vec![chat(1, 100, 3)], true));
    d.frame(vec![]);
    d.find("3");
    d.click("C");
    let sent = d.sent();
    assert!(matches!(
        sent[..],
        [Cmd::Load { before: 0, .. }, Cmd::Read(_)]
    ));
    d.enter(Modifiers::NONE);
    assert!(d.sent().is_empty(), "empty message");
    d.type_text("a");
    d.enter(Modifiers::SHIFT);
    d.type_text("b");
    assert!(d.sent().is_empty());
    d.enter(Modifiers::NONE);
    assert!(matches!(&d.sent()[..], [Cmd::Send(_, m)] if *m == text("a\nb")));

    d.frame(vec![]);
    d.type_text("more");
    d.apply(Event::Picked(user(1).id, vec!["a.txt".into()]));
    d.click_icon("Send (Enter)");
    let expected = Outgoing {
        files: vec!["a.txt".into()],
        ..text("more")
    };
    assert!(matches!(&d.sent()[..], [Cmd::Send(_, m)] if *m == expected));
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
    assert!(matches!(&d.sent()[..], [Cmd::Send(_, m)] if m.edit == Some(8) && m.text.len() == 5));
    let compose = |d: &Driver| d.app.account.threads[&user(1).id].compose.clone();
    assert_eq!(compose(&d), text("draft"), "the draft survives an edit");

    d.menu("mine");
    d.click("Reply");
    d.frame(vec![]);
    d.enter(Modifiers::NONE);
    let sent = d.sent();
    assert!(matches!(&sent[..], [Cmd::Send(_, m)] if m.reply_to == Some((8, "mine".into()))));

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
    d.click("Find a chat or person");
    d.type_text("CHAT2");
    d.frame(vec![]);
    d.find("chat2");
    d.enter(Modifiers::NONE);
    assert!(matches!(&d.sent()[..], [Cmd::FindPeople(q)] if q == "CHAT2"));
    d.apply(Event::People(vec![Chat {
        name: "New Person @new".into(),
        ..chat(9, 0, 0)
    }]));
    d.click("New Person @new");
    assert!(matches!(&d.sent()[..], [Cmd::Load { peer, .. }] if *peer == user(9)));

    assert!(!d.app.account.finding, "the names close again");

    d.click_icon("Search in this chat (Ctrl+F)");
    assert!(
        d.find("Search in this chat").y < 30.0,
        "the header is a slim bar"
    );
    d.type_text("word");
    d.enter(Modifiers::NONE);
    assert!(matches!(&d.sent()[..], [Cmd::SearchChat(p, q)] if *p == user(9) && q == "word"));
    d.apply(Event::Found(user(1).id, vec![msg(1, "wrong chat")]));
    assert!(d.app.account.results.is_none());
    d.apply(Event::Found(user(9).id, vec![msg(4, "a word")]));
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
fn circles_show_initials() {
    let initials = ["Anna Müller", "rust", "日本語チャット", "Мама 🎄", "🎄", ""].map(ui::initials);
    assert_eq!(initials, ["AM", "R", "日", "М", "🎄", ""]);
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
